//! The session as it runs, meaning the main agent's conversation, its turns, the
//! commands typed while it runs, and the session's terminal (`Managers`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arko_agents::Tool;
use arko_agents::builtins::{
    APPLY_DIFF_TOOL_NAME, ASK_USER_TOOL_NAME, CLOSE_QUESTIONS_TOOL_NAME, EDIT_FILE_TOOL_NAME,
};
use arko_agents::terminal::{MonitorTool, TerminalConfig, TerminalManager, TerminalTool};
use arko_ai::LLMClient;
use arko_workflows::notes::Note;
use arko_workflows::persistence::{EventLog, PersistenceConfig};
use arko_workflows::prelude::*;
use arko_workflows::services::{RUN_WORKFLOW_AGENT_TOOL_NAME, WorkflowServicesConfig};
use tokio::sync::{mpsc, oneshot};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::agents::{MAIN, NO_LIMIT, WORKER};
use crate::asking::Replied;
use crate::crew::Crew;
use crate::inputs::{Alert, Asker, Event, Inputs, alert_waits, unread_notes, waits_with};
use crate::openings::{Opening, Subjects};
use crate::remote::{
    Action, Confirm, Delivery, Level, Partial, REFRESH_MESSAGE, RefusalKind, Source, noun, plural,
};
use crate::sending::{Admitted, Phase, Read, Reply, joined};
use crate::session::{Mode, Session, Settings};
use crate::shell::{Shell, ShellTool};
use crate::status::Gauges;
use crate::tool_modes::SessionToolModes;
use crate::ui::{Control, Input, Output, Stats};
use crate::{
    agents, commands, context_window, conversations, crew, details, glyphs, handover, index,
    kept_notes, keys, mcp, message, outside, project, providers, remote, shell, skill_install,
    skills, ui, worker_tools,
};
use crate::{and_list, lock};

/// The session's terminal. Its manager runs the terminal tools' background
/// jobs and the `shell` tool's commands (held, with the shell's own
/// arguments, until one moves to the background) and keeps their logs in
/// the session's folder.
pub(crate) struct Managers {
    pub(crate) jobs: Arc<TerminalManager>,
    /// When the shell's commands move to the background, and those running.
    pub(crate) background: Arc<shell::Background>,
    /// Held while the monitor tools are defined as in a session with
    /// workers, though the workflow runs no monitors (with -p).
    no_workers: Option<Arc<NoWorkers>>,
}

/// Workers that never run, which a monitor can't outlast. With it the
/// manager defines its monitor tools as a workflow with workers does, so
/// that the stand-ins of a session continued with -p keep the definitions
/// its conversations were offered (and their prompt cache).
struct NoWorkers(tokio::sync::watch::Sender<u64>);

impl arko_agents::terminal::WorkerLiveness for NoWorkers {
    fn has_running_workers(&self, _owner: uuid::Uuid) -> bool {
        false
    }

    fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.0.subscribe()
    }
}

impl Managers {
    /// Opens it with outside access off ([`outside::Outside`] sets it) and
    /// the shell's commands kept in the foreground. Set
    /// [`background`](Self::background) before making the tools.
    pub(crate) fn open(session: &Session, shell: &Shell) -> Result<Self, String> {
        let mut config = TerminalConfig::new(session.jobs_dir())
            .with_memory_max_bytes(crate::command_memory::limit()?);
        config.shell = shell.program.clone();
        config.shell_args = shell.job_args.clone();
        config.command_guard = outside::command_guard();
        let jobs = TerminalManager::new(config).map_err(|error| {
            format!("could not open the session's terminal ({error}). Is it open in another Arko?")
        })?;
        Ok(Self {
            background: shell::Background::new(0, &jobs),
            jobs,
            no_workers: None,
        })
    }

    /// The monitor tools are defined as in a session with workers from now
    /// on, for a session whose workflow runs no monitors (-p) but whose
    /// conversations were offered them with workers.
    pub(crate) fn define_monitors_with_workers(&mut self) {
        let no_workers = Arc::new(NoWorkers(tokio::sync::watch::channel(0).0));
        let weak: std::sync::Weak<NoWorkers> = Arc::downgrade(&no_workers);
        self.jobs.add_worker_liveness(weak);
        self.no_workers = Some(no_workers);
    }

    pub(crate) fn list(&self) -> Vec<Arc<TerminalManager>> {
        vec![self.jobs.clone()]
    }

    /// The shell tool, which keeps the command channels of the runs it is
    /// bound to in `runs`, and the terminal and monitor tools.
    pub(crate) fn tools(&self, shell: &Shell, runs: Arc<handover::Runs>) -> Vec<Arc<dyn Tool>> {
        let mut tools: Vec<Arc<dyn Tool>> = vec![Arc::new(
            ShellTool::new(self.jobs.clone(), shell.clone(), self.background.clone())
                .keeping_runs(runs),
        )];
        for tool in TerminalTool::all(self.jobs.clone()) {
            tools.push(Arc::new(tool));
        }
        for tool in MonitorTool::all(self.jobs.clone()) {
            tools.push(Arc::new(tool));
        }
        tools
    }

    /// Stops the jobs still running.
    pub(crate) async fn shutdown(&self) {
        self.jobs.shutdown().await;
    }
}

/// What `/jobs` says of a running monitor, meaning what it watches, its alerts
/// and its lifetime or state ("lines that match error · 3 alerts · ends in 22
/// min", "a check every 60 s · for this session", "a check every 60 s ·
/// standing · paused").
fn monitor_about(info: &arko_agents::terminal::MonitorInfo) -> String {
    use arko_agents::terminal::MonitorLifetime;
    let mut parts = vec![crate::jobs::watching(&info.trigger, false)];
    if info.alerts > 0 {
        parts.push(plural(info.alerts, "alert", "alerts"));
    }
    let ends_in = |expires_at| match minutes_left(expires_at) {
        0 => "ends in less than a minute".to_string(),
        minutes => format!("ends in {minutes} min"),
    };
    match info.lifetime {
        MonitorLifetime::Timed => parts.push(ends_in(info.expires_at)),
        MonitorLifetime::WhileWorkersRun => {
            if info.expires_at > std::time::SystemTime::now() {
                parts.push(ends_in(info.expires_at));
            }
            parts.push("while workers run".to_string());
        }
        MonitorLifetime::Session => parts.push("for this session".to_string()),
        MonitorLifetime::Standing => {
            parts.push("standing".to_string());
            parts.push(if info.paused { "paused" } else { "active" }.to_string());
        }
        _ => {}
    }
    parts.join(" · ")
}

/// How many columns of the terminal a line can use, meaning its width less the
/// full-screen view's margin, or 78 where there is no terminal.
fn terminal_width() -> usize {
    #[cfg(feature = "tui")]
    let columns = termelon::terminal_size().map_or(80, |size| usize::from(size.width));
    #[cfg(not(feature = "tui"))]
    let columns: usize = 80;
    columns.saturating_sub(2)
}

/// `path`, with the home directory written as `~`.
fn with_tilde(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => Path::new("~").join(rest).display().to_string(),
        None => path.display().to_string(),
    }
}

/// `text` on one line, cut to at most `columns` terminal columns (a wide
/// character takes two) with a `…` where it is cut.
fn cut_columns(text: &str, columns: usize) -> String {
    let single = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if single.width() <= columns {
        return single;
    }
    let mut cut = String::new();
    let mut used = 1;
    for c in single.chars() {
        used += c.width().unwrap_or(0);
        if used > columns {
            break;
        }
        cut.push(c);
    }
    cut.push('…');
    cut
}

/// `path` with its leading folders replaced by `…/` until it fits
/// `columns`, or as short as that gets (its last folder or file).
fn shorten_path(path: &str, columns: usize) -> String {
    let (mut shown, mut rest) = (path.to_string(), path);
    while shown.width() > columns
        && let Some((_, tail)) = rest.split_once(['/', '\\'])
        && !tail.is_empty()
    {
        rest = tail;
        shown = format!("…/{rest}");
    }
    shown
}

/// The minutes from now to `expires_at`, to the nearest, with 0 for less than
/// one.
fn minutes_left(expires_at: std::time::SystemTime) -> u64 {
    let left = expires_at
        .duration_since(std::time::SystemTime::now())
        .unwrap_or_default();
    if left < Duration::from_secs(60) {
        0
    } else {
        (left.as_secs() + 30) / 60
    }
}

/// When the main agent's prompt cache expires, meaning its latest request, the
/// latest refresh that kept it warm, or (resumed) what the session's record
/// says of them, plus its lifetime less the safety margin
/// ([`lapses_at`](crate::cache_timer::lapses_at)), as the status line counts
/// them. `None` while either is unknown.
pub(crate) fn cache_expiry(stats: &crate::ui::Stats) -> Option<std::time::SystemTime> {
    let lapses = crate::cache_timer::lapses_at(stats.cache_refreshed_at?, stats.cache_lifetime?);
    Some(std::time::UNIX_EPOCH + Duration::from_millis(u64::try_from(lapses).ok()?))
}

/// The workflow's name in new sessions.
pub(crate) const WORKFLOW_NAME: &str = "arko";

/// What a session's checkpoint was saved with, meaning the workflow's name and the
/// agents' configurations. A resume needs both unchanged, so a session
/// keeps them when Arko changes its agents' instructions, or its name
/// (sessions saved before the rename to Arko have `fin`).
pub(crate) struct SavedSetup {
    pub(crate) name: String,
    /// The configuration of each agent's latest run.
    pub(crate) configs: std::collections::HashMap<String, arko_agents::AgentConfig>,
    /// The tools any run of the main agent or the workers offered that Arko
    /// has in some sessions only ([`optional_tool`]). Each saved run keeps
    /// its tools, so a resume registers stand-ins for those the session
    /// doesn't have.
    pub(crate) optional_tools: std::collections::BTreeSet<String>,
}

/// Whether Arko gives the tool `name` in some sessions only, meaning an MCP server's
/// tool of its own, the shell and terminal tools (and the monitors, which
/// -p leaves out), the search index's, and the worker profile tools (none
/// without workers).
fn optional_tool(name: &str) -> bool {
    mcp::split_tool_name(name).is_some()
        || agents::terminal_tool_names(true)
            .iter()
            .any(|tool| tool == name)
        || index::TOOL_NAMES.contains(&name)
        || name == crew::WORKER_OPTIONS
        || name == crew::SAVE_WORKER_PROFILE
}

/// The parts of a checkpoint [`saved_setup`] reads. The rest of a long
/// session's large checkpoint stays unparsed.
#[derive(serde::Deserialize)]
struct CheckpointSetup {
    workflow_name: String,
    /// The results with their tasks, in checkpoints from before task files.
    #[serde(default)]
    agent_results: Vec<AgentResult>,
    #[serde(default)]
    agent_runs: Vec<arko_workflows::persistence::state::AgentRunRecord>,
}

pub(crate) fn saved_setup(checkpoint: &Path, run_dir: &Path) -> Result<SavedSetup, String> {
    let unreadable = |error: String| {
        format!(
            "could not read the session's checkpoint {} ({error})",
            checkpoint.display()
        )
    };
    let text =
        std::fs::read_to_string(checkpoint).map_err(|error| unreadable(error.to_string()))?;
    let state: CheckpointSetup =
        serde_json::from_str(&text).map_err(|error| unreadable(error.to_string()))?;
    let mut configs = std::collections::HashMap::new();
    let mut optional_tools = std::collections::BTreeSet::new();
    // (A run under `--tools code` needs those it reaches from code too.)
    let mut offered = |config: &arko_agents::AgentConfig| {
        let tools = &config.tool_config;
        optional_tools.extend(
            tools
                .available_tool_names
                .iter()
                .chain(&tools.nested_only_tool_names)
                .filter(|name| optional_tool(name))
                .cloned(),
        );
    };
    for result in state.agent_results {
        offered(&result.info().agent_config);
        configs.insert(
            result.agent_name.clone(),
            result.info().agent_config.clone(),
        );
    }
    // (Every run's tools, as a resume checks them all.)
    for run in &state.agent_runs {
        if let Some(info) = &run.info {
            offered(&info.agent_config);
        }
    }
    // An agent's latest run holds its configuration, so only that run is
    // read, however many runs the session has, from the checkpoint, which
    // describes the run's task, or else from its task file.
    let latest: std::collections::HashMap<_, _> = state
        .agent_runs
        .into_iter()
        .map(|run| (run.agent_name.clone(), run))
        .collect();
    let images = arko_workflows::persistence::images::ImageFiles::in_run_dir(run_dir);
    for (agent, run) in latest {
        if let Some(info) = run.info {
            configs.insert(agent, info.agent_config);
            continue;
        }
        let path = run_dir.join(&run.task_file);
        let task = std::fs::read_to_string(&path)
            .map_err(|error| error.to_string())
            .and_then(|json| {
                images
                    .with(|| serde_json::from_str::<arko_agents::Task>(&json))
                    .map_err(|error| error.to_string())
            })
            .map_err(|error| {
                unreadable(format!(
                    "the checkpoint's task file {} for agent '{agent}' can't be loaded: {error}",
                    path.display()
                ))
            })?;
        configs.insert(agent, task.agent_config);
    }
    for latest in configs.values() {
        offered(latest);
    }
    Ok(SavedSetup {
        name: state.workflow_name,
        configs,
        optional_tools,
    })
}

/// [`unoffered_with`] for a session made by an Arko whose `start_agent`
/// takes `nested`.
#[cfg(test)]
pub(crate) fn unoffered(
    saved: &SavedSetup,
    fresh: &[(&str, &arko_agents::AgentConfig)],
) -> Option<String> {
    unoffered_with(saved, fresh, true)
}

/// What a resumed session's saved runs started without, in the tools and
/// skills Arko has now. `/tools` reports differences in tool mode.
/// A saved conversation or worker keeps the configuration it was saved with
/// until a handover gives it the session's, unless `/model` or `/new
/// continue` gave it its own, and new ones take the session's now. Claude
/// Code's compaction, in place of a handover, keeps it. `nested_known` is
/// whether the session was made by an Arko whose `start_agent` takes
/// `nested` ([`Settings::nested_start`]).
pub(crate) fn unoffered_with(
    saved: &SavedSetup,
    fresh: &[(&str, &arko_agents::AgentConfig)],
    nested_known: bool,
) -> Option<String> {
    let mut missing: Vec<&str> = Vec::new();
    let mut skills = false;
    // Whether the saved runs that lack something hand over, and whether
    // they compact.
    let (mut hand_over, mut compact) = (false, false);
    for (agent, fresh) in fresh {
        let Some(saved) = saved.configs.get(*agent) else {
            continue;
        };
        let mut lacks_any = false;
        let saved_tools = &saved.tool_config;
        let offered = &saved_tools.available_tool_names;
        let has = |name: &str| {
            offered.iter().any(|offered| offered == name) || saved_tools.is_nested_only(name)
        };
        let fresh_tools = &fresh.tool_config;
        for name in fresh_tools
            .available_tool_names
            .iter()
            .chain(&fresh_tools.nested_only_tool_names)
        {
            // One saved while the agents edited with apply_diff edits files
            // with it.
            let edits_with_apply_diff = name == EDIT_FILE_TOOL_NAME && has(APPLY_DIFF_TOOL_NAME);
            // One saved with a tool for each MCP tool reaches the servers
            // through those.
            let reaches_servers = name == mcp::MCP_TOOL_NAME
                && offered
                    .iter()
                    .any(|name| mcp::split_tool_name(name).is_some());
            if name == crate::code_mode::RUN_CODE
                || has(name)
                || edits_with_apply_diff
                || reaches_servers
            {
                continue;
            }
            lacks_any = true;
            if !missing.contains(&name.as_str()) {
                missing.push(name);
            }
        }
        // (The built-in skills are not the user's, so a session saved without
        // them is not told so.)
        let folders = |config: &arko_agents::AgentConfig| {
            config.skills_config.as_ref().is_some_and(|skills| {
                skills.workspace_source.is_some() || !skills.global_sources.is_empty()
            })
        };
        let lacks_skills = folders(fresh) && !folders(saved);
        skills |= lacks_skills;
        if lacks_any || lacks_skills {
            if agents::compacts(saved) {
                compact = true;
            } else {
                hand_over = true;
            }
        }
    }
    let mut parts = Vec::new();
    if missing.contains(&crew::START_AGENT) {
        parts.push("workers that run in parallel".to_string());
    } else if missing.contains(&crew::WORKER_OPTIONS)
        || missing.contains(&crew::SAVE_WORKER_PROFILE)
    {
        parts.push("the worker profile tools (worker_options and save_worker_profile)".to_string());
    }
    // An agent in Claude Code keeps the tools its conversation started with,
    // so one in a session made before a worker could start workers can't
    // pass `nested`, whatever the settings are now. (The other models are
    // offered the tool as it is now.)
    let nesting = !nested_known
        && fresh.iter().any(|(agent, fresh)| {
            *agent == MAIN
                && fresh.instructions.contains(agents::NESTING)
                && saved.configs.get(MAIN).is_some_and(|saved| {
                    saved.llm_config.model.provider == arko_ai::Provider::ClaudeCode
                })
        });
    if nesting && !missing.contains(&crew::START_AGENT) {
        parts.push("workers that start workers of their own (nested)".to_string());
        if saved.configs.get(MAIN).is_some_and(agents::compacts) {
            compact = true;
        } else {
            hand_over = true;
        }
    }
    if missing
        .iter()
        .any(|name| agents::FILE_TOOL_NAMES.contains(name))
    {
        parts.push("the file tools".to_string());
    }
    if missing.contains(&ASK_USER_TOOL_NAME) {
        parts.push("questions to you (ask_user)".to_string());
    }
    if missing.contains(&CLOSE_QUESTIONS_TOOL_NAME) && !missing.contains(&ASK_USER_TOOL_NAME) {
        parts.push("questions that don't stop its work (close_questions)".to_string());
    }
    if missing.contains(&message::MESSAGE_USER) {
        parts.push("answers to you while it works (message_user)".to_string());
    }
    if missing
        .iter()
        .any(|name| kept_notes::TOOL_NAMES.contains(name))
    {
        parts.push("kept notes (keep_note)".to_string());
    }
    if missing.iter().any(|name| index::TOOL_NAMES.contains(name)) {
        parts.push("the search index tools".to_string());
    }
    if missing.iter().any(|name| MonitorTool::NAMES.contains(name)) {
        parts.push("monitors (monitor_start)".to_string());
    }
    if missing.contains(&mcp::MCP_TOOL_NAME) {
        parts.push("MCP servers (mcp)".to_string());
    }
    let mut servers: Vec<&str> = Vec::new();
    for (server, _) in missing.iter().filter_map(|name| mcp::split_tool_name(name)) {
        if !servers.contains(&server) {
            servers.push(server);
        }
    }
    if !servers.is_empty() {
        parts.push(format!(
            "the tools of the MCP server{} {}",
            if servers.len() == 1 { "" } else { "s" },
            and_list(&servers)
        ));
    }
    if skills {
        parts.push("skills".to_string());
    } else if missing.contains(&skill_install::ADD_SKILL) {
        parts.push("saving skills (add_skill, edit_skill)".to_string());
    } else if missing.contains(&skill_install::EDIT_SKILL) {
        parts.push("updating skills (edit_skill)".to_string());
    }
    let named = |name: &str| {
        index::TOOL_NAMES.contains(&name)
            || mcp::split_tool_name(name).is_some()
            || name == mcp::MCP_TOOL_NAME
            || crew::LEAD_TOOL_NAMES.contains(&name)
            || crew::WORKER_TOOL_NAMES.contains(&name)
            || agents::FILE_TOOL_NAMES.contains(&name)
            || MonitorTool::NAMES.contains(&name)
            || name == ASK_USER_TOOL_NAME
            || name == CLOSE_QUESTIONS_TOOL_NAME
            || name == message::MESSAGE_USER
            || kept_notes::TOOL_NAMES.contains(&name)
            || skill_install::TOOL_NAMES.contains(&name)
    };
    let others = missing.iter().filter(|name| !named(name)).count();
    if others > 0 {
        parts.push(plural(others, "other tool", "other tools"));
    }
    if parts.is_empty() {
        return None;
    }
    // A handover gives a saved run the session's tools, and Claude Code's
    // compaction keeps its own.
    let handover = ", so they get them only from their next handover (those started after /model changed the model, or by /new continue, keep theirs).";
    let saved_ones = match (hand_over, compact) {
        (_, false) => handover.to_string(),
        (false, true) => ". Claude Code compacts them instead of handing over, so they keep what they started with.".to_string(),
        (true, true) => format!("{handover} Those that Claude Code compacts instead keep what they started with."),
    };
    Some(format!(
        "This session's saved conversations and workers started without {}{saved_ones} New conversations (/new) and new workers have them from the start.",
        and_list(&parts)
    ))
}

/// Where the conversation with the main agent stands.
#[derive(Clone)]
pub(crate) enum Conversation {
    /// The next message starts a conversation.
    New,
    /// The last turn ended with a reply, or paused at an error, so the next
    /// message continues it.
    Answered(AgentResult),
    /// The last turn was stopped, so the next message reopens it.
    Stopped(StoppedRun),
}

impl Conversation {
    /// The last turn ended with a reply, so news (a worker's report, a
    /// finished job, a monitor's alert) starts a turn. A run paused at an
    /// error waits for the user's next message instead.
    pub(crate) fn replied(&self) -> bool {
        matches!(self, Self::Answered(result) if result.status != AgentRunStatus::Paused)
    }
}

/// A change the next message makes to the conversation's prompt prefix.
enum Reconfiguration {
    Tools(crate::code_mode::Tools),
    Mode,
}

pub(crate) enum TurnEnd {
    Answered,
    Stopped,
    Failed,
    /// The user closed the input during the turn.
    Exit,
}

/// A message of the user's sent in place of the one at `index` of the
/// agent's conversation, edited or as it was (`Request::Edit`,
/// `Request::Regenerate`).
pub(crate) struct Resent {
    pub(crate) index: usize,
    /// Its words, as the transcript shows them.
    pub(crate) text: String,
    /// What the agent reads, its files' block before its words, when it
    /// has files.
    pub(crate) read: Option<String>,
    pub(crate) files: Vec<crate::attachments::SentFile>,
}

/// What starts a turn.
pub(crate) enum Prompt {
    /// The user's message.
    User(String),
    /// The workers' news, without a message from the user. `resent` is
    /// whether the news holds mail that reached the agent earlier but not
    /// whole.
    News { resent: bool },
    /// A background job of the agent's finished (with those that finished
    /// by then, by ID), without a message from the user. Its terminal
    /// update follows.
    Jobs(Vec<uuid::Uuid>),
    /// What the user typed during the last turn, which the agent finished
    /// before it read, without a new message.
    Unread,
    /// A monitor of the agent's alerted, or ends soon (the opening says
    /// which), without a message from the user. Its news follows. The
    /// monitors it is for come by ID.
    Monitor(Opening, Vec<uuid::Uuid>),
    /// A turn Arko stopped in the middle of goes on, without a message.
    Recover,
    /// The user answered or dismissed the agent's questions, without a
    /// message. The notes that say so follow.
    Answers,
}

impl Prompt {
    /// The opening of the turn's message, for a turn Arko starts while the
    /// agent waits for the user.
    fn opening(&self) -> Option<Opening> {
        match self {
            Prompt::News { resent: false } => Some(Opening::News),
            Prompt::News { resent: true } => Some(Opening::ResentNews),
            Prompt::Jobs(_) => Some(Opening::Job),
            Prompt::Monitor(opening, _) => Some(*opening),
            Prompt::Answers => Some(Opening::Answers),
            Prompt::User(_) | Prompt::Unread | Prompt::Recover => None,
        }
    }

    /// Whether Arko started the turn for news, the workers', a job's or a
    /// monitor's.
    fn is_news(&self) -> bool {
        matches!(
            self,
            Prompt::News { .. } | Prompt::Jobs(_) | Prompt::Monitor(..)
        )
    }
}

/// What became of the workers' news.
pub(crate) enum News {
    /// There is none (left).
    Done,
    /// The conversation isn't waiting for a message, so it goes with the
    /// user's next one.
    Waiting,
    /// The user stopped the turn it started.
    Stopped,
    /// The turn it started failed, so it waits for the next message, or news.
    Failed,
    /// The user quit during the turn it started.
    Exit,
}

pub(crate) struct Harness {
    pub(crate) settings: Settings,
    /// What the agents' configurations take from the providers (how the
    /// session reaches OpenAI models, how Claude Code runs). `/model`
    /// builds them again with it.
    pub(crate) providers: providers::Setup,
    pub(crate) session: Session,
    pub(crate) client: Arc<LLMClient>,
    /// The API keys, meaning what the client and the search indexes use, and which
    /// providers the session reaches (`/keys`).
    pub(crate) keys: Arc<keys::Keys>,
    pub(crate) main_config: arko_agents::AgentConfig,
    pub(crate) worker_config: arko_agents::AgentConfig,
    pub(crate) tools: Vec<Arc<dyn Tool>>,
    /// `run_code`, offered to the conversations whose configuration lists
    /// it (see `Settings::tools`) and kept for those saved with it.
    pub(crate) run_code: Arc<dyn Tool>,
    /// Tools Arko has that this session doesn't give (a chat's, the
    /// monitors with -p). A saved run offered one gets a stand-in with its
    /// definition.
    pub(crate) withheld: Vec<Arc<dyn Tool>>,
    /// The background mode of each tool the agents were given at the last
    /// open, by name ([`SessionToolModes`]).
    pub(crate) tool_modes: SessionToolModes,
    /// Hooks a test adds to the workflow each open builds.
    #[cfg(test)]
    pub(crate) test_hooks: Vec<(HookPoint, arko_workflows::hooks::HookCallback)>,
    /// Arko's folder.
    pub(crate) root: PathBuf,
    /// The MCP servers started, and what was left out and why.
    /// The MCP servers, and how the main agent adds and removes them.
    pub(crate) mcp: mcp::Session,
    /// The skill folders that exist.
    pub(crate) skill_folders: Vec<PathBuf>,
    /// Which built-in skills load automatically on which models, read from
    /// `builtin-skills.json` when the session started and kept as the
    /// session changes it.
    pub(crate) skill_load: crate::skill_load::LoadSettings,
    /// The search indexes, `None` when they couldn't be opened.
    pub(crate) indexes: Option<Arc<index::Indexes>>,
    /// In a resumed session, the tools (and skills) Arko has that the
    /// session's agents aren't offered, as they started without them.
    pub(crate) unoffered: Option<String>,
    pub(crate) output: Arc<Output>,
    pub(crate) stats: Arc<Mutex<Stats>>,
    pub(crate) workflow: Option<Arc<Workflow>>,
    pub(crate) printer: Option<(mpsc::UnboundedSender<Control>, tokio::task::JoinHandle<()>)>,
    pub(crate) conversation: Conversation,
    /// The session's conversations, and which one the next message goes
    /// to (`/new`, `/resume`).
    pub(crate) conversations: conversations::Conversations,
    /// The project's instruction files, as Arko found them (see `project`).
    pub(crate) project: project::Found,
    /// The notes the main agent keeps (see `kept_notes`).
    pub(crate) kept: Arc<kept_notes::KeptNotes>,
    /// What the user typed during a turn that the agent didn't read before
    /// the turn ended, so it goes with the next message.
    pub(crate) unread: Vec<crate::unread::Unread>,
    /// The conversation changed (`/new`, `/resume`). The next message names
    /// the workers still running, whose reports now come to it.
    pub(crate) switched: bool,
    /// Without a terminal, lines read during a turn wait for their own
    /// turns instead of reaching the agent as notes.
    pub(crate) queue_lines: bool,
    /// The user quit while a turn ran before the prompt opened.
    pub(crate) exiting: bool,
    /// The session switched between Chat and Agent. It closes, for the
    /// front end to open it again in its new mode.
    pub(crate) reopen: bool,
    /// An edited message (or one sent again) waits to start a turn, cutting
    /// the conversation back to its index (`Request::Edit`).
    pub(crate) edited: Option<Resent>,
    /// The next turn cuts the conversation back to this message first.
    pub(crate) cut_back: Option<usize>,
    /// The handover report the conversation it cuts back to its first
    /// message began from. The new first message keeps it.
    pub(crate) cut_report: Option<String>,
    /// The prompt cache is kept warm with a message (`REFRESH_MESSAGE`), because
    /// the provider takes no refresh out of band.
    pub(crate) refresh_turn: bool,
    /// Arko only waits for the workers to finish (no terminal). Requests
    /// that would start something are refused.
    pub(crate) only_workers: bool,
    /// The images the transcript shows.
    pub(crate) images: crate::images::Images,
    /// The images the user's next message (or note) sends, and as the
    /// transcript shows them.
    pub(crate) pending_images: Vec<arko_ai::Image>,
    pub(crate) pending_refs: Vec<crate::images::ImageRef>,
    /// Native workers. None when disabled or when resuming a legacy session.
    pub(crate) crew: Option<Arc<Crew>>,
    /// Puts the main agent's questions to the user.
    pub(crate) asker: Arc<Asker>,
    /// Arko sends one message and exits (-p).
    pub(crate) one_shot: bool,
    /// The model naming the session, which closes and stops with it.
    pub(crate) naming: crate::session_names::naming::Naming,
    /// `/exit` was typed with workers or background jobs running. The next
    /// one quits.
    pub(crate) exit_warned: bool,
    /// The background jobs the line prompt's last `/exit` warned of. The
    /// next `/exit` stops those, and asks again about any other.
    pub(crate) jobs_shown: Vec<uuid::Uuid>,
    /// The jobs the last `/jobs` listed, in its order, with their names, so
    /// `/jobs stop N` stops the one it showed as N.
    pub(crate) jobs_listed: Vec<(uuid::Uuid, String)>,
    /// Where the full-screen view, while it is up, is told to ask about
    /// the background jobs running (its quit popup).
    pub(crate) quit_popup: Option<mpsc::UnboundedSender<ui::QuitAsk>>,
    /// The front end asks before quitting with workers running too (an
    /// app), not only with background jobs.
    pub(crate) ask_about_workers: bool,
    /// Where the user's lines come from, the terminal or an app.
    pub(crate) input_source: Source,
    /// The app the session is open in, as people read its name.
    pub(crate) app_name: &'static str,
    /// The front end shows the web page's links itself. The transcript
    /// says where it serves without the key.
    pub(crate) shows_page_links: bool,
    /// The user was told that the workers' news waits for their message.
    pub(crate) news_hint_shown: bool,
    /// The user was told that a monitor's alert waits for their message.
    pub(crate) alert_hint_shown: bool,
    /// What the remote page shows, meaning the workflows' events, and what Arko
    /// says of the turns.
    pub(crate) feed: remote::Feed,
    /// The remote page's server, while it runs.
    pub(crate) remote: Option<remote::Server>,
    /// Where the page's actions go. [`Inputs`] reads them.
    pub(crate) remote_actions: mpsc::UnboundedSender<Action>,
    /// Where the page was last asked for, and the port it was served on, so
    /// `/remote` serves it there again.
    pub(crate) remote_bind: Option<(remote::Bind, u16)>,
    /// The figures of the page's status.
    pub(crate) gauges: Arc<Gauges>,
    /// The session's details as data, for the commands and for front ends.
    pub(crate) details: Arc<details::Details>,
    /// Outside access, which the user turns on and off (`/outside`).
    pub(crate) outside: Arc<outside::Outside>,
    /// The main agent's handover size, and the watch that asks for its
    /// handovers (`/handover`, `/handover-at`).
    pub(crate) handover: Arc<handover::Handover>,
    /// When the shell's commands move to the background, and those running
    /// (`/background-after`, Ctrl+B).
    pub(crate) background: Arc<shell::Background>,
    /// The main agent was told which of its background jobs Arko's last
    /// stop ended (or none were). It is, once per session.
    pub(crate) interrupted_told: bool,
    /// When the user last wrote (a message, a note, an answer, a command),
    /// or the session opened. Monitors' warnings wake the agent only for a
    /// while after it.
    pub(crate) user_active_at: std::time::SystemTime,
    /// The waits for the user's answers, meaning the main agent's questions it
    /// waits for, and the approvals Arko asked for it.
    pub(crate) waiting: Vec<crate::asking::Waiting>,
    /// The user's message starting the next turn as the agent reads it,
    /// labelled with the questions it answers and those still open.
    pub(crate) labelled: Option<String>,
    /// New conversations start on `main_config`, which isn't the one the
    /// workflow was built with (a switch changed it since).
    pub(crate) main_reconfigured: bool,
    /// The conversations `earlier_conversation` reads.
    pub(crate) earlier: Arc<crate::switch::Earlier>,
    /// The `/message` (its worker and words) that continues a worker whose
    /// prompt cache expired without asking again, meaning the one Arko just asked
    /// about, or one the user confirmed in a front end.
    pub(crate) continue_asked: Option<(String, String)>,
    /// The workflow's note board refuses what the user's sends post, so a
    /// test sees what a send does when it can't post its note.
    #[cfg(test)]
    pub(crate) notes_refused: bool,
}

impl Harness {
    pub(crate) fn workflow(&self) -> &Arc<Workflow> {
        self.workflow.as_ref().expect("the workflow is open")
    }

    /// Builds the workflow, from the session's latest checkpoint when
    /// `resume` is set, and starts printing its events.
    pub(crate) fn open(&mut self, resume: bool) -> Result<(), String> {
        let checkpoint = if resume {
            self.session.latest_checkpoint()
        } else {
            None
        };
        let saved = match &checkpoint {
            Some(checkpoint) => Some(saved_setup(checkpoint, &self.session.run_dir())?),
            None => None,
        };
        // New conversations, handed-over ones aside, and new workers get the
        // agents' configurations now, while each saved run (a conversation,
        // a worker) resumes with its own, its tools and prompt as they were
        // (`keep_saved_configs`). In a session that switched between Chat
        // and Agent, a saved conversation of the other mode takes the
        // session's on its next message (`reconfigure`).
        let mut unoffered = self.unoffered.clone();
        if let Some(saved) = &saved {
            // (A conversation of the other mode takes the session's on its
            // next message, so nothing to say of it.)
            let main_resumes = saved.configs.get(MAIN).is_some_and(|config| {
                config.tool_config.chat == (self.settings.mode == Mode::Chat)
            });
            let mut fresh = vec![(WORKER, &self.worker_config)];
            if main_resumes && self.settings.mode == Mode::Agent {
                fresh.insert(0, (MAIN, &self.main_config));
            }
            unoffered = unoffered_with(saved, &fresh, self.settings.nested_start);
        }
        let name = saved.as_ref().map_or(WORKFLOW_NAME, |saved| &saved.name);
        let main_config = self.main_config.clone();
        // The configuration of the conversation the session goes on in, meaning the
        // saved one's, unless its next message reconfigures it (one of the
        // other mode), or there is none.
        let going_on = saved
            .as_ref()
            .and_then(|saved| saved.configs.get(MAIN))
            .filter(|config| config.tool_config.chat == (self.settings.mode == Mode::Chat))
            .unwrap_or(&main_config)
            .clone();
        let mut builder = Workflow::builder()
            .name(name)
            .metadata(WorkflowMetadata {
                version: crate::build_info::ID.to_string(),
                ..Default::default()
            })
            .workspace(&self.settings.workspace)
            .llm_client(self.client.clone())
            .agent(MAIN, main_config.clone())
            // The size the user set, which isn't saved with the workflow.
            .agent_handover_threshold(MAIN, self.handover.threshold())
            .persistence(
                PersistenceConfig::new(self.session.run_dir())
                    .event_log(EventLog::LifecycleOnly)
                    .keep_last_checkpoints(3),
            )
            .disable_messaging()
            .cancel_grace_period(Duration::from_secs(10))
            .keep_saved_configs([MAIN])
            // A `load_skill` that finds no skill says one under Active Skills is
            // loaded already.
            .tool_result_interceptor(Arc::new(skills::NotFoundHint));
        // What the user types while the agent works reaches it as a note,
        // and it answers where they read it. (Without a terminal, lines
        // wait for their own turn and no note comes.)
        if !self.queue_lines
            && let Some(hint) = agents::operator_note_hint(&going_on)
        {
            builder = builder.notes_reply_hint(MAIN, hint);
        }
        // Each tool's own background mode, by name, for the calls that can move
        // to the background (`Act::moves`).
        let mut modes = SessionToolModes::framework();
        for tool in &self.tools {
            modes.main.note(tool);
            builder = builder.agent_tool(MAIN, tool.clone());
        }
        // The MCP servers are `mcp`, offered to the conversations whose
        // configuration lists it (every new one), and a tool for each tool
        // of a running server, for the conversations saved with those, which
        // keep their tool list and their prompt cache. Neither is offered to
        // a conversation that doesn't list it. A server's own tool checks
        // that its run may reach the server, as `mcp` does.
        let access: Arc<dyn arko_agents::mcp::McpAccess> =
            Arc::new(mcp::Access::new(self.crew.as_ref()));
        let lead_tool = self.mcp.lead_tool(access.clone());
        modes.main.note(&lead_tool);
        builder = builder.resume_only_agent_tool(MAIN, lead_tool);
        let direct = self.mcp.servers.hub.direct_tools(access.clone());
        modes.main.note(&self.run_code);
        builder = builder.resume_only_agent_tool(MAIN, self.run_code.clone());
        let mut registered: std::collections::HashSet<String> =
            self.tools.iter().map(|tool| tool.name()).collect();
        registered.insert(self.run_code.name());
        // The definitions of those a saved run offers are kept with the
        // session, for a later session in which their server doesn't run.
        if let Some(saved) = &saved {
            let offered = direct
                .iter()
                .filter(|tool| saved.optional_tools.contains(&tool.name()))
                .map(|tool| tool.definition());
            if let Err(error) = mcp::keep_offered_definitions(&self.session.dir, offered) {
                log::warn!("{error}");
            }
        }
        for tool in direct {
            registered.insert(tool.name());
            modes.main.note(&tool);
            builder = builder.resume_only_agent_tool(MAIN, tool);
        }
        // The main agent's new conversations are offered a tool their
        // configuration lists, and a saved conversation one it was saved
        // with (one saved before the main agent had `message_user`, kept
        // notes or `add_skill` has none of them).
        let offers = |tool: &Arc<dyn Tool>| {
            main_config
                .tool_config
                .available_tool_names
                .contains(&tool.name())
        };
        let mut own: Vec<Arc<dyn Tool>> = vec![
            Arc::new(message::MessageUser { worker: false }),
            Arc::new(kept_notes::KeepNote {
                notes: self.kept.clone(),
                crew: self.crew.clone(),
            }),
            Arc::new(kept_notes::ForgetNote {
                notes: self.kept.clone(),
                crew: self.crew.clone(),
            }),
        ];
        // The main agent saves and removes skills.
        own.extend(skill_install::tools(self.skill_context(&main_config)));
        // A conversation that carries an earlier one over reads it (see
        // `switch`). Its configuration lists the tool.
        own.push(Arc::new(crate::earlier::EarlierConversation(
            self.earlier.clone(),
        )));
        registered.insert(crate::earlier::TOOL_NAME.to_string());
        for tool in own {
            modes.main.note(&tool);
            builder = if offers(&tool) {
                builder.agent_tool(MAIN, tool)
            } else {
                builder.resume_only_agent_tool(MAIN, tool)
            };
        }
        // The file tools ask before they write into a general folder's
        // `.arko`. Each stands in for the built-in tool of its name, for the
        // runs whose configuration lists that, so no tool list changes.
        let guarded = crate::general_writes::guard(&self.asker.approvals);
        for tool in &guarded {
            registered.insert(tool.name());
            builder = builder.resume_only_agent_tool(MAIN, tool.clone());
        }
        builder = builder.user_input_handler(self.asker.clone());
        let legacy = self.settings.max_workers > 0
            && saved
                .as_ref()
                .and_then(|saved| saved.configs.get(MAIN))
                .is_some_and(|config| {
                    !config
                        .tool_config
                        .available_tool_names
                        .iter()
                        .any(|name| name == crew::START_AGENT)
                });
        if legacy {
            self.crew = None;
            unoffered = Some(match unoffered.take() {
                Some(note) => format!("{note}\n{}", crew::LEGACY_NOTICE),
                None => crew::LEGACY_NOTICE.into(),
            });
            for name in crew::LEGACY_TOOL_NAMES
                .iter()
                .copied()
                .chain([RUN_WORKFLOW_AGENT_TOOL_NAME])
            {
                let tool: Arc<dyn Tool> = Arc::new(crew::LegacyTool(name));
                modes.main.note(&tool);
                builder = builder.agent_tool(MAIN, tool);
            }
        }
        if self.settings.max_workers > 0 {
            builder = builder
                .agent(WORKER, self.worker_config.clone())
                .keep_saved_configs([WORKER])
                // The workers' size the user set, for every worker run.
                .agent_handover_threshold(WORKER, self.handover.workers_threshold());
            for tool in &self.tools {
                modes.worker.note(tool);
                builder = builder.agent_tool(WORKER, tool.clone());
            }
            modes.worker.note(&self.run_code);
            builder = builder.resume_only_agent_tool(WORKER, self.run_code.clone());
            for tool in &guarded {
                builder = builder.resume_only_agent_tool(WORKER, tool.clone());
            }
            // A worker answers the user who writes to it (a worker saved
            // before workers had it isn't offered it).
            let message: Arc<dyn Tool> = Arc::new(message::MessageUser { worker: true });
            modes.worker.note(&message);
            builder = builder.agent_tool(WORKER, message);
            let worker_tool = self.mcp.worker_tool(access.clone());
            modes.worker.note(&worker_tool);
            builder = builder.resume_only_agent_tool(WORKER, worker_tool);
            // A worker's call of a server's own tool also needs a server
            // workers may reach.
            for tool in self.mcp.servers.hub.worker_direct_tools(access) {
                modes.worker.note(&tool);
                builder = builder.resume_only_agent_tool(WORKER, tool);
            }
            if legacy {
                for name in crew::LEGACY_TOOL_NAMES {
                    let tool: Arc<dyn Tool> = Arc::new(crew::LegacyTool(name));
                    modes.worker.note(&tool);
                    builder = builder.agent_tool(WORKER, tool);
                }
            }
        }
        if let Some(crew) = &self.crew {
            crew.set_retry_cap(self.settings.worker_retry_cap);
            crew.set_peer_messages(self.settings.peer_messages);
            // The main agent chooses and saves the workers' profiles.
            for tool in worker_tools::tools(
                crew.clone(),
                self.keys.clone(),
                self.stats.clone(),
                self.asker.clone(),
                self.handover.clone(),
            ) {
                modes.main.note(&tool);
                builder = builder.agent_tool(MAIN, tool);
            }
            let weak = Arc::downgrade(crew);
            builder = builder
                .workflow_services(
                    WorkflowServicesConfig::default()
                        .allow_caller(MAIN)
                        // (The start hook gives the start tools to the
                        // workers started with `nested` only.)
                        .allow_caller(WORKER)
                        .allow_target(WORKER),
                )
                .subagents(crew.config())
                .hook(
                    HookPoint::PreToolExecution,
                    Arc::new(move |hook| {
                        if hook.agent_name.as_deref() == Some(MAIN)
                            && let Some(run) = hook.agent_run_id
                            && let Some(crew) = weak.upgrade()
                        {
                            crew.lead_run(run);
                        }
                        HookResult::Continue
                    }),
                );
            // Any agent's `message_agent` to a worker whose cache expired
            // says what continuing it costs first, unless the call
            // confirms it.
            let weak = Arc::downgrade(crew);
            builder = builder.hook(
                HookPoint::PreToolExecution,
                Arc::new(move |hook| {
                    if hook.tool_name.as_deref() == Some(crew::MESSAGE_AGENT)
                        && let Some(params) = &hook.tool_params
                        && let Some(crew) = weak.upgrade()
                        && let Some(why) = crew.uncached_refusal(params)
                    {
                        return HookResult::Reject(why);
                    }
                    HookResult::Continue
                }),
            );
        }
        // A saved run resumes with each tool it offers. Those this session
        // doesn't have (a server that doesn't run, and a chat runs none, the
        // search index's or the monitors without them, the worker profile
        // tools without workers) get stand-ins that say so, for those runs.
        // Each is offered with the definition the run had, so its tool list
        // stays the same, with Arko's own tools' as Arko has them, and a server's
        // as the session kept it. (A session last opened by an Arko that
        // didn't keep them has none for a server's tools.)
        if let Some(saved) = &saved {
            if self.crew.is_some() {
                registered
                    .extend([crew::WORKER_OPTIONS, crew::SAVE_WORKER_PROFILE].map(String::from));
            }
            let mut definitions = mcp::offered_definitions(&self.session.dir);
            definitions.extend(
                self.withheld
                    .iter()
                    .map(|tool| tool.definition())
                    .chain(index::tool_definitions())
                    .chain(worker_tools::definitions())
                    .map(|definition| (definition.name.clone(), definition)),
            );
            let agents: &[&str] = if self.settings.max_workers > 0 {
                &[MAIN, WORKER]
            } else {
                &[MAIN]
            };
            for name in saved
                .optional_tools
                .iter()
                .filter(|name| !registered.contains(*name))
            {
                for agent in agents {
                    let stand_in = if mcp::split_tool_name(name).is_none() {
                        mcp::UnstartedTool::unavailable(name.clone())
                    } else if self.settings.mode == Mode::Chat {
                        mcp::UnstartedTool::in_chat(name.clone())
                    } else {
                        mcp::UnstartedTool::not_running(name.clone())
                    };
                    let stand_in: Arc<dyn Tool> =
                        Arc::new(stand_in.offered_as(definitions.get(name).cloned()));
                    match *agent {
                        MAIN => modes.main.note(&stand_in),
                        _ => modes.worker.note(&stand_in),
                    }
                    builder = builder.resume_only_agent_tool(*agent, stand_in);
                }
            }
        }
        // After the crew's hook, so a call it refuses doesn't act.
        builder = builder.hook(HookPoint::PreToolExecution, self.outside.hook());
        #[cfg(test)]
        for (point, hook) in &self.test_hooks {
            builder = builder.hook(point.clone(), hook.clone());
        }
        // The images the tools return, for the transcript.
        builder = builder.tool_image_sink(Arc::new(crate::images::ToolImages {
            feed: self.feed.clone(),
            images: self.images.clone(),
        }));
        // Long calls can move to the background (Ctrl+B, or after the
        // session's time), except with -p, where nothing is there to move
        // them and Arko ends with the turn.
        if !self.one_shot
            && let Some(jobs) = self.background.manager()
        {
            builder = builder.background_jobs(jobs);
        }
        if let Some(checkpoint) = checkpoint {
            builder = builder.resume_from(checkpoint);
            // The saved workers' runs are checked as the workflow is built.
            if let Some(crew) = &self.crew {
                crew.detach();
            }
        }
        // A rebuild that fails leaves the session on the workflow it has,
        // whose start hook goes on choosing and checking new workers.
        let failed = |harness: &Self, error: String| {
            if harness.workflow.is_some()
                && let Some(crew) = &harness.crew
            {
                crew.reattach();
            }
            Err(error)
        };
        let workflow = match builder.build() {
            Ok(workflow) => Arc::new(workflow),
            Err(error) => return failed(self, error.to_string()),
        };
        // The conversation the session goes on in. Its task is read now,
        // before anything moves to the new workflow, so a task file of it
        // that can't be read fails the open, as it did when a resume read
        // every task.
        let conversations = self.conversations_on_open(&workflow, resume);
        let lead = conversations.current_run();
        if let Some(latest) = lead.and_then(|run| workflow.agent_result(run))
            && let Err(error) = latest.task()
        {
            return failed(self, error.to_string());
        }
        // The calls that can move to the background while they run, where
        // any can, as their tools' own modes say, with the workflow they
        // run in.
        let moves = !self.one_shot && self.background.manager().is_some();
        self.feed.set_tool_modes(&modes, moves);
        self.tool_modes = modes;
        self.unoffered = unoffered;
        // New conversations start on the configuration it was built with.
        self.main_reconfigured = false;
        self.earlier.attach(&workflow);
        let mut configs = vec![going_on, main_config];
        if self.settings.max_workers > 0 {
            configs.push(self.worker_config.clone());
        }
        // (The saved runs' too, which keep theirs.)
        self.outside.attach(
            &workflow,
            configs
                .iter()
                .chain(saved.iter().flat_map(|saved| saved.configs.values())),
        );
        // (Its sizes go by the conversation the session goes on in, below.)
        self.handover.watch(&workflow);
        self.kept.follow(&workflow);
        let (control, controls) = mpsc::unbounded_channel();
        let task = tokio::spawn(ui::print_events(
            workflow.subscribe_events_lossless(),
            controls,
            self.output.clone(),
            self.stats.clone(),
            self.settings.show_thinking,
            configs[0].tool_config.ends_task_with_text(),
            Some(Arc::downgrade(&workflow)),
            Some(self.feed.clone()),
        ));
        *lock(&self.gauges.workflow) = Some(workflow.clone());
        *lock(&self.gauges.crew) = self.crew.clone();
        if let Some((_, old)) = self.printer.replace((control, task)) {
            old.abort();
        }
        // The conversation the session was in goes on.
        self.conversations = conversations;
        if resume {
            self.save_conversations();
        }
        self.conversation = conversation_of(&workflow, lead);
        {
            // The conversation the session goes on in hands over and holds
            // as its own configuration says (it may run another model than
            // the session's latest), and a new one as the main agent's.
            let current = lead.and_then(|run| workflow.agent_result(run)).map_or_else(
                || self.main_config.clone(),
                |result| result.info().agent_config.clone(),
            );
            self.handover
                .configure_for(&current, &self.providers.openai_auth);
            // What the main agent's model accepts, and (resumed) how much
            // of it the conversation takes, before its next request says.
            self.take_window(&current);
            let mut stats = lock(&self.stats);
            let task = match &self.conversation {
                Conversation::Answered(result) => result.task().ok(),
                Conversation::Stopped(run) => run.result.task().ok(),
                Conversation::New => None,
            };
            let size = task.and_then(|task| task.current_conversation_context_size());
            if let Some(size) = size {
                stats.context_tokens = Some(size);
            }
            drop(stats);
            // And how long its prompt cache has left, as the session's
            // record has it.
            self.restore_cache(size.is_some());
            self.tell_monitors_of_the_window();
        }
        if let Some(crew) = &self.crew {
            crew.attach(&workflow, lead);
            if resume {
                // (Told before they're relaunched, so they read it at their
                // first step.)
                self.tell_workers_of_stopped_jobs(&workflow);
                workflow.resume_subagents();
                crate::blocking(|| crate::peers::tell_of_ended(&workflow));
            }
        }
        *crate::lock(&self.asker.workflow) = Arc::downgrade(&workflow);
        self.workflow = Some(workflow);
        self.publish_conversations();
        self.update_earlier();
        self.details.set_unoffered(self.unoffered.clone());
        self.publish_tools();
        self.publish_cache_route();
        self.publish_details();
        Ok(())
    }

    /// The status takes what the main agent's model in `config` accepts,
    /// and how long its prompt cache lasts, as the provider says (Claude
    /// Code's shows in its cache writes), for the conversation the session
    /// opens in, one it goes back to, and a new one.
    pub(crate) fn take_window(&self, config: &arko_agents::AgentConfig) {
        let model = &config.llm_config.model;
        let chatgpt = model.provider == arko_ai::Provider::OpenAI
            && self.settings.openai_auth == Some(providers::OpenAiAuth::ChatGpt);
        let mut stats = lock(&self.stats);
        let changed = stats.main_model.as_deref() != Some(model.id.as_str());
        stats.context_window = self
            .providers
            .openai_auth
            .windows()
            .effective_max_input_tokens(model, chatgpt);
        stats.main_model = Some(model.id.clone());
        let lifetime = arko_ai::prompt_cache::prompt_cache_lifetime(
            model,
            &config.llm_config.generation_config,
            chatgpt,
        );
        stats.learns_cache_lifetime = model.provider == arko_ai::Provider::ClaudeCode;
        if !stats.learns_cache_lifetime || stats.cache_lifetime.is_none() || changed {
            stats.cache_lifetime = match lifetime {
                arko_ai::PromptCacheLifetime::Known(lifetime) => Some(lifetime),
                _ => None,
            };
        }
    }

    /// How many skills of the user's own the agents have, in the skill
    /// folders. The built-in ones every session has aren't counted.
    fn own_skills(&self) -> usize {
        skills::scan(
            &self.skill_folders,
            &self.settings.builtin_skills,
            &self.settings.workspace,
        )
        .iter()
        .filter(|skill| skill.skipped.is_none() && !skill.embedded)
        .count()
    }

    /// What the full-screen view's banner shows, meaning the session's top-level
    /// facts, and its notes (`notes` first, meaning what Arko said before the
    /// session started).
    pub(crate) fn header(&self, model_note: Option<String>) -> ui::Banner {
        let mut tools = Vec::new();
        tools.extend(self.mcp.servers.summary());
        let mut notes: Vec<(String, Option<Level>)> = Vec::new();
        let count = self.own_skills();
        if count > 0 {
            tools.push(plural(count, "skill", "skills"));
        }
        tools.extend(self.indexes.as_ref().and_then(|indexes| indexes.summary()));
        if let Some(crew) = &self.crew
            && !crew.is_empty()
        {
            notes.push((
                "The session's workers are kept. /workers lists them.".to_string(),
                None,
            ));
        }
        if let Some(note) = &self.unoffered {
            notes.push((note.clone(), Some(Level::Warn)));
        }
        if self.outside.is_on() {
            notes.push((
                "Outside access is on, so the agents may change files outside the working directory. /outside off turns it off."
                    .to_string(),
                Some(Level::Warn),
            ));
        }
        ui::Banner {
            model: self.settings.describe(&self.settings.main),
            workers: self.workers_summary(),
            workspace: self.settings.workspace.display().to_string(),
            session: self.session.id.clone(),
            project: Some(self.project_names()).filter(|names| !names.is_empty()),
            tools,
            model_note,
            notes,
        }
    }

    /// The session's top-level facts at the line prompt (`boxed` says the
    /// full-screen view draws them as its banner instead), then the start
    /// of a new conversation or a resumed one.
    pub(crate) fn banner(&self, new: bool, boxed: bool) {
        if !boxed {
            self.loose_banner();
        }
        self.banner_end(new);
    }

    /// The facts as lines, as the line prompt shows them.
    pub(crate) fn loose_banner(&self) {
        let out = &self.output;
        out.line(&format!(
            "{} {} · {}",
            out.bold("Arko"),
            self.settings.describe(&self.settings.main),
            self.workers_summary()
        ));
        out.line(&out.dim(&format!(
            "{} · session {}{}",
            self.settings.workspace.display(),
            self.session.id,
            Some(self.project_names())
                .filter(|names| !names.is_empty())
                .map(|names| format!(" · {names} loaded"))
                .unwrap_or_default()
        )));
        let mut extras = Vec::new();
        extras.extend(self.mcp.servers.summary());
        let count = self.own_skills();
        if count > 0 {
            extras.push(plural(count, "skill", "skills"));
        }
        extras.extend(self.indexes.as_ref().and_then(|indexes| indexes.summary()));
        if !extras.is_empty() {
            out.line(&out.dim(&extras.join(" · ")));
        }
        if let Some(crew) = &self.crew
            && !crew.is_empty()
        {
            out.line(&out.dim(
                "The session's workers are kept. /workers lists them, and the agent can continue them.",
            ));
        }
        if let Some(note) = &self.unoffered {
            out.line(&out.warn(note));
        }
        // The risky setting is the one worth a line.
        if self.outside.is_on() {
            out.line(&out.warn(&self.outside.describe()));
        }
    }

    /// A new conversation's hint, or a resumed one's history and notice.
    pub(crate) fn banner_end(&self, new: bool) {
        self.count_questions();
        // Notes kept for the agent that Arko stopped before posting, or the
        // workflow before saving, are posted now.
        self.settle_answer_notes();
        let out = &self.output;
        // A session started in a general folder says so as it starts.
        let general = self.general_folder_notice();
        if new {
            if let Some(notice) = &general {
                self.say(Level::Warn, notice);
            }
            out.echo(&out.dim(
                "Type a message (end a line with \\ to continue it). While the agent works, what you type adds to its task, and Ctrl-C stops the turn. /help lists the commands.",
            ));
            return;
        }
        // The conversation so far, for the clients (the web page, the
        // full-screen view). They start with what was said.
        self.show_questions_of(self.conversations.current_run());
        if let Some(run) = self
            .conversations
            .current_run()
            .and_then(|run| self.workflow().agent_result(run))
            && let Ok(task) = run.task()
        {
            self.feed.restore_conversation(
                run.agent_run_id,
                &task.conversation.messages,
                task.agent_config.tool_config.ends_task_with_text(),
                &self.images,
            );
            self.end_restored_jobs(run.agent_run_id);
        }
        if let Some(tools) = self.tools_notice() {
            self.say(Level::Info, &tools);
        }
        if let Conversation::Answered(result) = &self.conversation {
            if result
                .task()
                .is_ok_and(|task| task.conversation.messages.is_empty())
            {
                // A branch before its conversation's first message.
                out.echo(&out.dim("Resumed. Your next message starts this branch's conversation."));
            } else if let Some(reply) = last_reply(result) {
                out.echo(&out.dim("Resumed. The last reply is below."));
                out.echo(&reply);
            } else {
                out.echo(&out.dim("Resumed."));
            }
            self.feed.notice(Level::Info, "Resumed.");
        } else if self.conversations.current.is_none() && self.conversations.has_earlier() {
            self.say(
                Level::Info,
                "Resumed. The next message starts a new conversation. /resume goes back to the last one.",
            );
        } else {
            self.say(Level::Info, "Resumed.");
        }
        if let Some(notice) = &general {
            self.say(Level::Warn, notice);
        }
    }

    /// What a session whose agents work in a general folder, such as the
    /// home folder, says as it starts, or nothing in a project.
    pub(crate) fn general_folder_notice(&self) -> Option<String> {
        let workspace = &self.settings.workspace;
        (self.settings.mode == Mode::Agent && crate::arko_dir::general::is_general(workspace))
            .then(|| {
                format!(
                    "{} is a general folder, not a project. What agents save for this project applies to every session started here, and the safety checks protect less. Consider starting Arko in the folder you're working on.",
                    crate::arko_dir::general::shown(workspace)
                )
            })
    }

    /// When the main agent and new workers hand over (or compact).
    pub(crate) fn handover_facts(&self) -> details::HandoverFacts {
        let workers_at = self.new_workers_handover_at();
        let workers_model_size = (workers_at != self.workers_group_handover_at())
            .then(|| handover::worker_model_label(&self.worker_config.llm_config.model));
        details::HandoverFacts {
            main_at: self.handover.at(),
            main_compacts: self.handover.compacts(),
            workers_at: workers_at.unwrap_or(
                self.settings
                    .worker
                    .handover_at
                    .unwrap_or(self.settings.handover_at),
            ),
            workers_compact: agents::compacts(&self.worker_config),
            workers_model_size,
        }
    }

    /// The session's facts, as `/session` says them.
    pub(crate) fn session_facts(&self) -> details::SessionFacts {
        let settings = &self.settings;
        let model = |model: &agents::ModelSettings| details::ModelFacts {
            model: model.model.clone(),
            shown: settings.describe(model),
            effort: model.effort,
            fast: model.fast,
            cache_1h: model.cache_1h,
        };
        details::SessionFacts {
            id: self.session.id.clone(),
            dir: self.session.dir.clone(),
            workspace: settings.workspace.clone(),
            title: settings.title.clone(),
            created: settings.created,
            main: model(&settings.main),
            workers: (settings.max_workers > 0).then(|| details::WorkersFacts {
                model: model(&settings.worker),
                max_running: (settings.max_workers != NO_LIMIT).then_some(settings.max_workers),
            }),
            handover: self.handover_facts(),
            text_replies: settings.text_replies,
            cc_compact: !settings.cc_handover,
            project_files: settings.project_instructions,
            project_workers: self
                .has_workers()
                .then_some(settings.worker_project_instructions),
            outside: self.outside.is_on(),
            background_after: self.background.after().map_or(0, |after| after.as_secs()),
            show_thinking: settings.show_thinking,
            hide_thinking: settings.hide_thinking,
        }
    }

    /// Tells the session's details what changed, meaning what front ends read and
    /// the commands say.
    pub(crate) fn publish_details(&self) {
        // The conversation's own configuration once it started, else the
        // one a new conversation gets.
        let config = self
            .conversation_result()
            .map_or(&self.main_config, |run| &run.info().agent_config);
        let auto_loaded = config
            .skills_config
            .as_ref()
            .map(|skills| skills.embedded_auto_load.clone())
            .unwrap_or_default();
        self.details
            .publish_session(self.session_facts(), self.settings.clone(), auto_loaded);
    }

    /// The workers, as the banner and `/session` say it.
    pub(crate) fn workers_summary(&self) -> String {
        let mut text = match self.settings.max_workers {
            0 => return "no workers".to_string(),
            NO_LIMIT => "parallel workers".to_string(),
            n if self.crew.is_some() => {
                format!("up to {}", plural(n, "parallel worker", "parallel workers"))
            }
            n => format!("up to {}", plural(n, "worker", "workers")),
        };
        if self.settings.worker != self.settings.main {
            text.push_str(&format!(
                " on {}",
                self.settings.describe(&self.settings.worker)
            ));
        }
        text
    }

    /// After a crash, the turn that was running goes on where it was saved.
    /// Continues a turn Arko stopped in the middle of. The user may quit
    /// during it (`exiting`).
    pub(crate) async fn restart_unfinished(&mut self, input: &mut Inputs) {
        if let Conversation::Stopped(run) = &self.conversation
            && matches!(run.restart, Restart::Recover)
        {
            self.say(
                Level::Info,
                "The last turn didn't finish (Arko stopped while it ran), so it continues now.",
            );
            if let TurnEnd::Exit = self.turn(Prompt::Recover, input).await {
                self.exiting = true;
            }
        }
    }

    pub(crate) async fn repl(&mut self, input: &mut Inputs) {
        let mut last_interrupt: Option<Instant> = None;
        loop {
            // Keep-warm wakes the loop for its next refresh, or to stop.
            // shortcut: it refreshes only between turns, not while a question
            // waits for its answer, since arko_workflows refuses to refresh a
            // run that waits in a host handler, until it can.
            let (event, mut reply) = match self.keep_warm_wake() {
                Some(at) => {
                    tokio::select! {
                        next = input.next_event(true) => next,
                        () = tokio::time::sleep_until(tokio::time::Instant::from_std(at)) => {
                            Box::pin(self.keep_warm_tick(crate::keep_warm::Moment::now())).await;
                            continue;
                        }
                    }
                }
                None => input.next_event(true).await,
            };
            // A stop, a quit and the like are accepted as they are read.
            if !event.is_send() {
                reply.accept(Delivery::Command, None);
            }
            let sent = match event {
                Event::Woken => {
                    if let News::Exit = self.deliver_news(input).await {
                        break;
                    }
                    continue;
                }
                Event::Finished(finished) => {
                    if let News::Exit = self.deliver_finished(finished, input).await {
                        break;
                    }
                    continue;
                }
                Event::Alert(alert) => {
                    if let News::Exit = self.deliver_alert(alert, input).await {
                        break;
                    }
                    continue;
                }
                Event::Input(Some(Input::Background(agent))) => {
                    self.move_to_background(&agent);
                    continue;
                }
                // (Asked as the turn ended.)
                Event::Question(question) => {
                    self.question_asked(question);
                    continue;
                }
                Event::Request(request) => {
                    Box::pin(self.request(request, input.waiting())).await;
                    // It switched between Chat and Agent. It opens again.
                    if self.reopen {
                        break;
                    }
                    // The cache is kept warm with a message.
                    if std::mem::take(&mut self.refresh_turn) {
                        self.feed
                            .user(REFRESH_MESSAGE, Source::App, Delivery::Refresh);
                        let refresh = Prompt::User(REFRESH_MESSAGE.into());
                        if let TurnEnd::Exit = self.turn(refresh, input).await {
                            break;
                        }
                        continue;
                    }
                    // An edited message, or one sent again.
                    let Some(resent) = self.edited.take() else {
                        continue;
                    };
                    self.cut_back = Some(resent.index);
                    let shown = std::mem::take(&mut self.pending_refs);
                    let Resent {
                        text, read, files, ..
                    } = resent;
                    self.feed
                        .user_with_files(&text, Source::App, Delivery::Turn, shown, files);
                    // The agent reads its files' block before its words.
                    self.labelled = read;
                    if let TurnEnd::Exit = self.turn(Prompt::User(text), input).await {
                        break;
                    }
                    if let News::Exit = self.deliver_news(input).await {
                        break;
                    }
                    continue;
                }
                Event::Input(None | Some(Input::Eof)) => {
                    // Without a terminal, the workers finish first.
                    if self.queue_lines {
                        self.finish_workers(input).await;
                    }
                    break;
                }
                Event::Input(Some(Input::Quit(agreed))) => {
                    if self.mirrored(|harness| harness.may_exit(agreed)) {
                        break;
                    }
                    continue;
                }
                Event::Input(Some(Input::Interrupt)) => {
                    if last_interrupt.is_some_and(|at| at.elapsed() < Duration::from_secs(3)) {
                        let shown = self.jobs_shown.clone();
                        if self.mirrored(|harness| harness.may_exit(Some(shown))) {
                            break;
                        }
                        continue;
                    }
                    last_interrupt = Some(Instant::now());
                    self.output
                        .line(&self.output.dim("(Ctrl-C again, Ctrl-D or /exit to quit)"));
                    continue;
                }
                Event::Input(Some(Input::AnswerQuestions(answers))) => {
                    if self.answer_questions(answers, &mut reply).is_some()
                        && let News::Exit = self.deliver_answers(input).await
                    {
                        break;
                    }
                    continue;
                }
                Event::Input(Some(Input::DismissQuestions(ids))) => {
                    if self.dismiss_questions(ids, &mut reply).is_some()
                        && let News::Exit = self.deliver_answers(input).await
                    {
                        break;
                    }
                    continue;
                }
                Event::Input(Some(Input::AnswerApprovals(answers))) => {
                    self.answer_approvals(answers, Some(self.input_source), &mut reply);
                    continue;
                }
                Event::Remote(Action::AnswerApprovals(answers)) => {
                    self.answer_approvals(answers, Some(Source::Web), &mut reply);
                    continue;
                }
                Event::Remote(Action::AnswerQuestions(answers)) => {
                    if self.answer_questions(answers, &mut reply).is_some()
                        && let News::Exit = self.deliver_answers(input).await
                    {
                        break;
                    }
                    continue;
                }
                Event::Remote(Action::DismissQuestions(ids)) => {
                    if self.dismiss_questions(ids, &mut reply).is_some()
                        && let News::Exit = self.deliver_answers(input).await
                    {
                        break;
                    }
                    continue;
                }
                // (The page's stop never quits Arko.)
                Event::Remote(Action::Stop) => {
                    self.feed.notice(Level::Info, "No turn is running.");
                    continue;
                }
                Event::Remote(action @ (Action::Background { .. } | Action::StopJob { .. })) => {
                    self.page_job_action(action);
                    continue;
                }
                event => match self.read_sent(event, reply, input, Phase::Idle).await {
                    Read::Sent(sent) => sent,
                    Read::Done | Read::Other => continue,
                },
            };
            let (text, read, files_words, files, source, attached, mut reply) =
                match self.admit(sent, Phase::Idle) {
                    None => continue,
                    Some(Admitted::Command {
                        command,
                        source,
                        confirmed,
                        reply,
                    }) => {
                        if self
                            .run_command(&command, source, Phase::Idle, input, reply, confirmed)
                            .await
                        {
                            break;
                        }
                        continue;
                    }
                    Some(Admitted::Message {
                        text,
                        read,
                        files_words,
                        files,
                        source,
                        attached,
                        reply,
                    }) => (text, read, files_words, files, source, attached, reply),
                };
            let text = text.as_str();
            let shown = std::mem::take(&mut self.pending_refs);
            // What the user typed that the agent didn't read goes first, as
            // the message carries it.
            self.feed.notes_sent(&typed_parts(&self.unread));
            let item = self
                .feed
                .user_with_files(text, source, Delivery::Turn, shown, files);
            // A message that answers questions reaches the agent as their
            // note, which a turn of its own delivers.
            let (prompt, delivery, not_posted) = match self.reply_text(&read, &attached) {
                Replied::Plain { text: labelled, .. } => {
                    self.labelled = Some(labelled);
                    (Prompt::User(text.to_string()), Delivery::Turn, None)
                }
                Replied::Noted { not_posted, .. } | Replied::Answered { not_posted } => {
                    (Prompt::Answers, Delivery::Answer, not_posted)
                }
            };
            // It went, so the turn starts with it.
            let partial = self.partly(&reply, Vec::new(), joined(not_posted, files_words));
            reply.accept_partly(delivery, Some(item), partial);
            if let TurnEnd::Exit = self.turn(prompt, input).await {
                break;
            }
            if let News::Exit = self.deliver_news(input).await {
                break;
            }
        }
    }

    /// Prints `text` (dim, or as a warning or an error) and shows it on the
    /// remote page.
    pub(crate) fn say(&self, level: Level, text: &str) {
        self.echo_line(level, text);
        self.feed.notice(level, text);
    }

    /// Prints the line a turn Arko started opens with, and shows it on the
    /// remote page as that line, with what it says beside the workers' rows
    /// (`beside_rows`, [`Opening::beside_rows`]).
    fn say_opening(&self, text: &str, beside_rows: Option<String>) {
        self.echo_line(Level::Info, text);
        self.feed.turn_opening(text, beside_rows.as_deref());
    }

    pub(crate) fn echo_line(&self, level: Level, text: &str) {
        let out = &self.output;
        out.echo(&match level {
            Level::Info => out.dim(text),
            Level::Warn => out.warn(text),
            Level::Error => out.error(text),
        });
    }

    /// Shows in the terminal what was typed on the remote page.
    pub(crate) fn echo_web(&self, text: &str) {
        let out = &self.output;
        out.echo(&format!(
            "{} {}",
            out.accent(&format!("web {}", ui::PROMPT.trim_end())),
            text.trim().replace('\n', "\n  ")
        ));
    }

    /// Why the command can't be run from where it was typed, if it can't, as when
    /// the page can't quit Arko or turn itself off.
    pub(crate) fn terminal_only(&self, command: &str, source: Source) -> Option<String> {
        (source == Source::Web && commands::find(command).is_some_and(|c| c.terminal_only()))
            .then(|| format!("{command} works only at the terminal."))
    }

    /// Why `line` (as typed, its leading spaces kept) isn't sent, when it
    /// reads as a command that isn't one ([`commands::unknown`]), with the
    /// closest command where it was typed.
    pub(crate) fn unknown_command(&self, line: &str, source: Source) -> Option<String> {
        match source {
            Source::Web => commands::unknown(line, commands::on_page()),
            Source::Terminal | Source::App => commands::unknown(line, commands::of_session()),
        }
    }

    /// Runs `run` with what the harness prints shown on the remote page
    /// too, as a command's output.
    pub(crate) fn mirrored<R>(&mut self, run: impl FnOnce(&mut Self) -> R) -> R {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let tee = Tee {
            to: self.output.clone(),
            lines: lines.clone(),
        };
        // In colour, so that each line's level (a warning, an error) is
        // known. Tee prints it plain where the terminal has no colour.
        let mirror = Arc::new(Output::new(Some(Box::new(tee)), false).colored());
        let output = std::mem::replace(&mut self.output, mirror);
        let result = run(self);
        self.output = output;
        // The lines of one level go together, as one block of output.
        let lines = std::mem::take(&mut *lock(&lines));
        let mut block: Vec<String> = Vec::new();
        let mut level = None;
        for (line_level, line) in lines {
            if line_level != level && !block.is_empty() {
                self.feed
                    .output_at(&remote::plain(&block.join("\n")), level);
                block.clear();
            }
            level = line_level;
            block.push(line);
        }
        if !block.is_empty() {
            self.feed
                .output_at(&remote::plain(&block.join("\n")), level);
        }
        result
    }

    /// `/remote` starts the page (on the address given, else where it was
    /// last, else 127.0.0.1), or shows its links again, with a new code.
    /// `/remote off` stops it, and `/remote new-key` ends the links and the
    /// page's sessions.
    pub(crate) async fn remote_command(&mut self, command: &str) {
        let argument = command.strip_prefix("/remote").unwrap_or_default().trim();
        match argument {
            "" if self.remote.is_some() => {
                if let Some(addr) = self.remote.as_ref().map(remote::Server::addr) {
                    let code = self.gauges.pairing.new_code();
                    self.announce_remote(addr, &code);
                }
            }
            "" | "on" => {
                let bind = self.remote_bind.map(|(bind, _)| bind).unwrap_or_default();
                self.start_remote(bind).await;
            }
            qr if qr == "qr" || qr.starts_with("qr ") => self.remote_qr(qr[2..].trim()),
            answer
                if ["allow", "deny"]
                    .iter()
                    .any(|word| answer.split_whitespace().next() == Some(*word)) =>
            {
                self.answer_device(answer)
            }
            "off" => {
                let text = if self.remote.is_some() {
                    "The web page is off, and its links and sessions no longer work. /remote starts it again."
                } else {
                    "The web page isn't on."
                };
                // Its sessions end also when it isn't on.
                self.stop_page().await;
                self.output.line(&self.output.dim(text));
            }
            "new-key" => match self.new_page_key().await {
                Err(error) => self.say(Level::Error, &ui::sentence(&error)),
                Ok(None) => self
                    .output
                    .line("The web page's sessions ended. /remote starts it with a new link."),
                Ok(Some(_)) => {}
            },
            other => match remote::parse_bind(other) {
                Ok(bind) => self.start_remote(bind).await,
                Err(error) => self.output.line(
                    &self
                        .output
                        .error(&format!("{error}. /remote also takes qr, off or new-key.")),
                ),
            },
        }
    }

    /// `/remote allow [N]` lets in the device that waits as request N, or the
    /// only one waiting, and `/remote deny [N]` turns it away.
    pub(crate) fn answer_device(&self, argument: &str) {
        let out = &self.output;
        let mut words = argument.split_whitespace();
        let allow = words.next() == Some("allow");
        let waiting = self.gauges.pairing.requests();
        let id = match (words.next(), waiting.as_slice()) {
            (Some(number), _) => match number.parse::<u64>() {
                Ok(id) => id,
                Err(_) => {
                    out.line(&out.error(&format!("`{number}` isn't a request's number.")));
                    return;
                }
            },
            (None, [request]) => request.id,
            (None, []) => {
                out.line("No device asks to open the web page.");
                return;
            }
            (None, more) => {
                out.line(&device_requests(more));
                return;
            }
        };
        match self.gauges.pairing.answer(id, allow) {
            // (The transcript says so, and the line prompt here.)
            Some(request) if allow => {
                out.echo(&format!("{} can open the web page.", request.named()));
            }
            Some(request) => out.line(&format!("Turned away {}.", request.named())),
            None => out.line(&out.error(&format!("No device asks as request {id}."))),
        }
    }

    /// Tells the web page's clients it is stopping and ends its sessions,
    /// even if the page is off.
    pub(crate) async fn stop_page(&mut self) {
        if self.remote.is_some() {
            self.feed
                .notice(Level::Warn, "The web page was turned off.");
            self.stop_remote().await;
        }
        self.gauges.pairing.forget();
    }

    /// Ends the page's links and sessions, and tells its clients the old
    /// links no longer work. A running page keeps its port, with a new code.
    pub(crate) async fn new_page_key(&mut self) -> Result<Option<remote::Page>, String> {
        self.gauges.pairing.forget();
        match self.remote_bind.filter(|_| self.remote.is_some()) {
            // On the same port, so the old links are dead.
            Some((bind, _)) => {
                self.feed.notice(
                    Level::Warn,
                    "The web page has a new key, so the old links and sessions no longer work.",
                );
                self.serve_page(bind).await.map(Some)
            }
            None => Ok(None),
        }
    }

    /// Serves the web page where `bind` says, in place of the one running,
    /// and prints its links. What goes wrong is printed too.
    pub(crate) async fn start_remote(&mut self, bind: remote::Bind) {
        self.start_remote_with_fallback(bind, false).await;
    }

    pub(crate) async fn start_remote_with_fallback(&mut self, bind: remote::Bind, fallback: bool) {
        match self.serve_page_with_fallback(bind, fallback).await {
            Ok(page)
                if fallback
                    && bind
                        .port
                        .is_some_and(|port| port != 0 && port != page.addr.port()) =>
            {
                self.feed.notice(Level::Info, &format!(
                    "The preferred web page port {} is in use. The page is served on port {} instead.",
                    bind.port.unwrap(), page.addr.port()
                ));
            }
            Ok(_) => {}
            Err(error) => self.output.line(&self.output.error(&ui::sentence(&error))),
        }
    }

    /// Serves the web page where `bind` says, in place of the one running,
    /// and prints its links, or why it isn't served. A page that
    /// can't be served where `bind` says leaves the one running as it was.
    /// On another port, the new page starts before the old one stops. On
    /// the old one's port, the old one stops first, and starts again where
    /// it was when the new one can't (its clients log in again with the key
    /// they hold).
    pub(crate) async fn serve_page(&mut self, bind: remote::Bind) -> Result<remote::Page, String> {
        self.serve_page_with_fallback(bind, false).await
    }

    async fn serve_page_with_fallback(
        &mut self,
        bind: remote::Bind,
        fallback: bool,
    ) -> Result<remote::Page, String> {
        // A page served before is served on its port again, if it is free.
        let earlier = self.remote_bind.map(|(_, port)| port);
        let served = self.remote.as_ref().map(remote::Server::addr);
        let same_port = served.is_some_and(|addr| match bind.port {
            Some(port) if port != 0 => port == addr.port(),
            _ => earlier == Some(addr.port()),
        });
        let start = |harness: &Self, bind: remote::Bind, earlier: Option<u16>| {
            let start = if fallback {
                remote::start_preferred
            } else {
                remote::start
            };
            start(
                bind,
                earlier,
                harness.gauges.pairing.clone(),
                remote::Info {
                    model: harness.settings.describe(&harness.settings.main),
                    workspace: harness.settings.workspace.display().to_string(),
                    session: harness.session.id.clone(),
                    app: harness.app_name.to_string(),
                },
                harness.feed.clone(),
                harness.images.clone(),
                harness.remote_actions.clone(),
                harness.gauges.clone(),
                remote::Project {
                    workspace: harness.settings.workspace.clone(),
                    root: harness.root.clone(),
                },
            )
        };
        // On another port, the new page shows before the old one stops, so
        // someone can answer approvals all along.
        let (server, replaced) = match served {
            Some(old) if same_port => {
                self.stop_remote().await;
                match start(self, bind, earlier) {
                    Ok(server) => (server, None),
                    Err(error) => {
                        let again = remote::Bind {
                            ip: old.ip(),
                            port: Some(old.port()),
                        };
                        match start(self, again, None) {
                            Ok(server) => {
                                self.show_page(&server);
                                self.remote = Some(server);
                            }
                            Err(_) => {
                                let text = "The web page was turned off, as it couldn't be served again where it was.";
                                self.feed.notice(Level::Warn, text);
                            }
                        }
                        return Err(error);
                    }
                }
            }
            _ => (start(self, bind, earlier)?, self.remote.take()),
        };
        self.remote_bind = Some((bind, server.addr().port()));
        // A new code before the status has the page, so no reading of it
        // shows a code about to give way.
        let code = self.gauges.pairing.new_code();
        self.show_page(&server);
        let page = self.announce_remote(server.addr(), &code);
        self.remote = Some(server);
        if let Some(replaced) = replaced {
            replaced.stop().await;
        }
        Ok(page)
    }

    /// The page `server` serves, in the status (before its links are said,
    /// so a view that waits for the page finds it as they come). The status
    /// gives its links the code out when it's read.
    fn show_page(&self, server: &remote::Server) {
        let (links, note) = remote::links(server.addr(), "");
        let page = remote::Page {
            addr: server.addr(),
            links,
            note,
        };
        *lock(&self.gauges.page) = Some(page);
        self.gauges.touch();
        // The user can answer approvals there.
        self.asker.approvals.set_page_served(true);
    }

    /// Stops the web page, and its streams end, and so does its link's code.
    /// Its saved sessions outlast it, for when it starts again (see
    /// [`Self::stop_page`]).
    pub(crate) async fn stop_remote(&mut self) {
        if let Some(server) = self.remote.take() {
            lock(&self.gauges.page).take();
            self.gauges.pairing.end_code();
            self.gauges.touch();
            self.asker.approvals.set_page_served(false);
            server.stop().await;
        }
    }

    /// Prints the links to the page with `code`, a new one, best first, and
    /// a QR code of the first that other devices can open, and returns the
    /// page with them.
    pub(crate) fn announce_remote(&self, addr: std::net::SocketAddr, code: &str) -> remote::Page {
        let out = &self.output;
        let (links, note) = remote::links(addr, code);
        let page = remote::Page {
            addr,
            links: links.clone(),
            note: note.clone(),
        };
        // The transcript, which the page's clients read too, says where the
        // page is served, without the code, where a full-screen view or an
        // app shows the links itself.
        if self.shows_page_links || !out.at_line_prompt() {
            let mut lines = vec!["The web page is served at these addresses.".to_string()];
            lines.extend(links.iter().map(|link| {
                let address = link.url.split('#').next().unwrap_or_default();
                format!("  {address}")
            }));
            lines.push(if self.shows_page_links {
                format!("Its links are in {}.", self.app_name)
            } else {
                "/remote shows its links.".to_string()
            });
            out.line(&lines.join("\n"));
            return page;
        }
        let mut lines = Vec::new();
        for (n, link) in links.iter().enumerate() {
            let interface = link
                .interface
                .as_ref()
                .map(|name| out.dim(&format!("  ({name}, {})", link.kind.label())))
                .unwrap_or_default();
            lines.push(format!(
                "{} {}{interface}",
                if n == 0 {
                    out.bold("Web page")
                } else {
                    " ".repeat("Web page".len())
                },
                link.url
            ));
        }
        out.line(&lines.join("\n"));
        if let Some(note) = note {
            out.line(&out.warn(&note));
        }
        if links.iter().all(|link| link.loopback) {
            out.line(&out.dim(
                "Only this machine can open it. For a phone, use /remote 0.0.0.0 (the network's devices, Tailscale's too) or an SSH tunnel.",
            ));
        }
        out.line(&out.warn(&format!(
            "{} The page isn't encrypted, so on a network you don't trust, use an SSH tunnel or Tailscale. /remote off stops the page.",
            remote::LINK_WORKS_ONCE
        )));
        let others = links.iter().filter(|link| !link.loopback).count();
        if glyphs::symbols() != glyphs::Symbols::Ascii
            && let Some(link) = links.iter().find(|link| !link.loopback)
            && let Some(code) = remote::qr_lines(&link.url)
        {
            if others > 1 {
                out.echo(&out.dim(&format!(
                    "The QR code opens the first link{}. /remote qr INTERFACE shows another.",
                    place(link)
                )));
            }
            // (The full-screen view shows it in an overlay that stays.)
            out.echo(&code.join("\n"));
        }
        page
    }

    /// `/remote qr [INTERFACE]` shows the QR code of the page's first link that
    /// other devices can open, or of the one on `interface` (a name or an
    /// address).
    pub(crate) fn remote_qr(&self, interface: &str) {
        let out = &self.output;
        let Some(addr) = self.remote.as_ref().map(remote::Server::addr) else {
            out.line("The web page isn't on. /remote starts it.");
            return;
        };
        // The page's clients read the transcript too, and the link and its
        // QR code hold the link's code. An app shows them itself, and the
        // full-screen view in the overlay `/remote qr` opens there.
        if self.shows_page_links {
            out.line(&format!(
                "The web page's links and QR codes are in {}.",
                self.app_name
            ));
            return;
        }
        if !out.at_line_prompt() {
            return;
        }
        let (links, note) = remote::links(addr, &self.gauges.pairing.code());
        if interface.is_empty()
            && let Some(note) = note
        {
            out.line(&out.warn(&note));
        }
        let link = match qr_link(&links, interface, addr) {
            Ok(link) => link,
            Err(error) => {
                out.line(&out.error(&error));
                return;
            }
        };
        if glyphs::symbols() == glyphs::Symbols::Ascii {
            out.line(&format!(
                "With ARKO_SYMBOLS=ascii the terminal shows no QR code. The link{} is {}",
                place(link),
                link.url
            ));
            return;
        }
        match remote::qr_lines(&link.url) {
            Some(code) => {
                out.line(&format!("{}{}", link.url, out.dim(&place(link))));
                out.line(&code.join("\n"));
            }
            None => out.line(&out.error("The link is too long for a QR code.")),
        }
    }

    /// Handles commands available while the session runs, such as `/outside`.
    /// Returns whether it handled `command`.
    pub(crate) fn live_command(&mut self, command: &str, source: Source) -> bool {
        let Some((name, argument)) = split_live_command(command) else {
            return false;
        };
        // (It shows as the user's message to the worker, not as a command.)
        if name == "/message" {
            self.message_command(argument, source, &mut Reply::default(), false);
            return true;
        }
        self.feed.user(command, source, Delivery::Command);
        match name {
            "/outside" => self.outside_command(argument),
            "/model" => self.model_command(argument),
            "/keys" => self.keys_command(argument, source),
            "/openrouter" => self.openrouter_command(argument),
            "/chatgpt" => self.chatgpt_command(argument, source),
            "/daybreak" => self.daybreak_command(argument),
            "/session-names" => self.session_names_command(argument),
            "/handover" => self.handover_command(),
            "/text-replies" => self.text_replies_command(argument),
            "/tools" => self.tools_command(argument),
            "/cc-compact" => self.cc_compact_command(argument),
            "/project-instructions" => self.project_command(argument),
            "/builtin-skills" => self.builtin_skills_command(argument),
            "/background-after" => self.background_after_command(argument),
            "/monitor-wakes" => self.monitor_wakes_command(argument),
            "/keep-warm" => self.keep_warm_command(argument),
            "/worker-models" => self.worker_models_command(argument),
            "/worker-billing" => self.worker_billing_command(argument),
            "/api-budget" => self.api_budget_command(argument),
            "/worker-depth" => self.worker_depth_command(argument),
            "/worker-retry-cap" => self.worker_retry_cap_command(argument),
            "/peer-messages" => self.peer_messages_command(argument),
            "/message-copies" => self.message_copies_command(argument),
            "/extensions" => self.extensions_command(argument),
            "/profiles" => self.profiles_command(argument),
            "/jobs" => self.jobs_command(argument),
            "/notes" => self.notes_command(argument),
            "/mcp" => self.mcp_command(argument),
            "/approve" => self.approve_command(true, argument),
            "/reject" => self.approve_command(false, argument),
            "/context-window" => self.context_window_command(argument),
            _ => self.handover_at_command(argument),
        }
        // (A setting it changed shows in the status and the details.)
        self.gauges.touch();
        self.publish_details();
        true
    }

    /// Does what the front end asks, and answers it. `waiting` is whether
    /// input waits to be read ([`Inputs::waiting`]).
    pub(crate) async fn request(&mut self, request: crate::engine::Request, waiting: bool) {
        use crate::engine::Request;
        // While a turn runs, the agent's configuration stays as it is. While
        // Arko only waits for the workers (no terminal), nothing starts.
        let busy = if self.feed.activity().working {
            Some("Wait for the turn to end.")
        } else if self.only_workers {
            Some("Arko is only waiting for the workers now.")
        } else {
            None
        };
        let working = busy.is_some();
        let wait = busy.unwrap_or_default();
        match request {
            Request::Rename { title, reply } => {
                let renamed = self.session.rename(&title);
                if renamed.is_ok() {
                    self.publish_title();
                }
                let _ = reply.send(renamed);
            }
            Request::MoveCall { item, reply } => {
                let _ = reply.send(self.move_call(Some(item)));
            }
            Request::StopJob { job, reply } => {
                let _ = reply.send(self.stop_job(job).map(|_| ()));
            }
            Request::ChatInstructions { reply, .. }
            | Request::SwitchMode { reply, .. }
            | Request::Edit { reply, .. }
            | Request::Regenerate { reply }
                if working =>
            {
                let _ = reply.send(Err(wait.into()));
            }
            Request::Branch { reply, .. } if working => {
                let _ = reply.send(Err(wait.into()));
            }
            Request::RefreshCache { reply } if working => {
                let _ = reply.send(Err(wait.into()));
            }
            Request::RefreshCache { reply } => {
                let _ = reply.send(self.refresh_cache().await);
            }
            Request::KeepWarm { limits, reply } => {
                let _ = reply.send(self.keep_warm_request(limits));
            }
            Request::ReloadKeepWarmSetting { reply } => {
                self.reload_keep_warm_setting();
                let _ = reply.send(Ok(()));
            }
            Request::ExportConversation { reply } => {
                let _ = reply.send(self.export_conversation(working || waiting).await);
            }
            // (The session reads a send as the user's input, and never gets
            // it here.)
            Request::Send { reply, .. } => {
                let _ = reply.send(crate::Verdict::closed());
            }
            // (The web page doesn't change the agent, also during a turn.)
            Request::ShareWebPage { bind, reply } => {
                let served = match bind.as_deref().map(str::trim) {
                    // The network, never where it was served before.
                    None | Some("") => Ok(remote::Bind::network()),
                    Some(bind) => remote::parse_bind(bind),
                };
                let served = match served {
                    Ok(bind) => Box::pin(self.serve_page(bind)).await,
                    Err(error) => Err(error),
                };
                let _ = reply.send(served);
            }
            Request::StopWebPage { reply } => {
                Box::pin(self.stop_page()).await;
                let _ = reply.send(Ok(()));
            }
            Request::NewWebPageKey { reply } => {
                let _ = reply.send(Box::pin(self.new_page_key()).await);
            }
            Request::Branch { before, reply } => {
                let _ = reply.send(self.branch(before));
            }
            Request::Edit {
                item,
                message,
                reply,
            } => {
                let edited = self
                    .attach(message.images)
                    .and_then(|()| self.edit(item, message.text));
                if edited.is_err() {
                    self.pending_images.clear();
                    self.pending_refs.clear();
                }
                let _ = reply.send(edited);
            }
            Request::Regenerate { reply } => {
                let _ = reply.send(self.regenerate());
            }
            Request::ChatInstructions { text, reply } => {
                let _ = reply.send(self.set_chat_instructions(text));
            }
            Request::SwitchMode {
                to,
                workspace,
                reply,
            } => {
                let _ = reply.send(self.switch_mode(to, workspace));
            }
        }
    }

    /// A session whose question file is missing or older than the count
    /// it keeps numbers its next questions after those its conversations'
    /// tasks asked.
    fn count_questions(&self) {
        if !self.feed.questions_need_count() {
            return;
        }
        let last = self
            .workflow()
            .context()
            .agent_results
            .read()
            .iter()
            .filter(|result| result.agent_name == MAIN)
            .filter_map(|result| result.task().ok().map(|task| task.questions.asked))
            .max()
            .unwrap_or(0);
        self.feed.questions_counted(last);
    }

    fn next_reconfiguration<'a>(
        &self,
        conversation: &'a Conversation,
    ) -> Option<(&'a AgentResult, Reconfiguration)> {
        let result = match conversation {
            Conversation::New => return None,
            // A run paused at an error goes on with the message alone. The
            // message after it changes it.
            Conversation::Answered(result) if result.status == AgentRunStatus::Paused => {
                return None;
            }
            Conversation::Answered(result) => result,
            // A run recovered takes no message, and one reopened keeps its
            // configuration. The message after it changes it.
            Conversation::Stopped(run) if run.restart != Restart::Continue => return None,
            Conversation::Stopped(run) => &run.result,
        };
        let config = &result.info().agent_config;
        let chat = config.tool_config.chat;
        if self.settings.mode == Mode::Agent
            && !chat
            && let Some(&target) = self.settings.tools_pending.get(&result.agent_run_id)
            && agents::tools_of(config) != target
        {
            return Some((result, Reconfiguration::Tools(target)));
        }
        (self.keeps_run_configs() && chat != (self.settings.mode == Mode::Chat))
            .then_some((result, Reconfiguration::Mode))
    }

    /// Whether the next message keeps the current prompt and tools.
    pub(crate) fn next_message_reuses_cache(&self) -> bool {
        self.next_reconfiguration(&self.conversation).is_none()
    }

    /// A switch between Chat and Agent uses the session's configuration and
    /// folder. `/tools` changes just the current conversation's tools.
    fn continue_options(&self, conversation: &Conversation) -> ContinueOptions {
        let options = ContinueOptions::new();
        let Some((result, change)) = self.next_reconfiguration(conversation) else {
            return options;
        };
        if let Reconfiguration::Tools(target) = change {
            let mut config = result.info().agent_config.clone();
            agents::set_tools(&mut config, target);
            return options.reconfigure(config);
        }
        let options = options.reconfigure(self.main_config.clone());
        if self.settings.mode == Mode::Agent
            && result
                .task()
                .is_ok_and(|task| task.current_working_directory != self.settings.workspace)
        {
            options.workspace(&self.settings.workspace)
        } else {
            options
        }
    }

    /// The user's message `item` started the turn just made, at message
    /// `at` of the conversation or after it (or, when the conversation was
    /// handed over during the turn, as the fresh one's latest with its
    /// words). It can be edited at the index the task gives it.
    fn mark_message(&self, item: u64, at: usize) {
        let (Some(task), Some(item)) = (self.conversation_task(), self.feed.main_item(item)) else {
            return;
        };
        let words = item.text.trim();
        // A turn of the user's own words, not one that merely holds them (a
        // handover's report that quotes them).
        let turns: Vec<arko_agents::UserTurn> = task
            .user_turns()
            .into_iter()
            .filter(|turn| {
                turn.kind != arko_agents::UserTurnKind::ContextUpdate
                    && remote::shown_words(&turn.text) == words
            })
            .collect();
        let turn = turns
            .iter()
            .find(|turn| turn.index >= at)
            .or_else(|| turns.last());
        if let Some(turn) = turn {
            self.feed.mark_message(item.id, turn.index);
        }
    }

    /// The user's message `item` edited to `text`. The conversation is cut
    /// back to just before it, and `text` starts a turn in its place (in
    /// `repl`). Its files stay, as files the agent reads where they are, and
    /// images go again only as the edit sends them. Refused, saying why,
    /// while a worker runs, and for a message the conversation no longer has
    /// (one before a handover, or of another conversation).
    fn edit(&mut self, item: u64, text: String) -> Result<(), String> {
        let text = text.trim().to_string();
        if command(&text).is_some() {
            return Err("A command can't take a message's place.".into());
        }
        self.workers_stopped()?;
        let index = self.message_at(item, "edited")?;
        let (read, files) = self
            .sent_at(index)
            .and_then(|sent| crate::attachments::resent(&sent, &text, false))
            .map_or((None, Vec::new()), |(read, files)| (Some(read), files));
        if text.is_empty() && files.is_empty() {
            return Err("The message is empty.".into());
        }
        self.resend(
            item,
            Resent {
                index,
                text,
                read,
                files,
            },
        );
        Ok(())
    }

    /// Why a message can't be sent in place of another now, while a worker
    /// runs.
    fn workers_stopped(&self) -> Result<(), String> {
        match self
            .crew
            .as_ref()
            .and_then(|crew| crew.running().first().cloned())
        {
            Some(worker) => Err(format!(
                "{worker} is running. Wait for the workers or stop them first."
            )),
            None => Ok(()),
        }
    }

    /// The user's message `item` sent again as `resent`. The conversation
    /// is cut back to just before it, and `resent` starts a turn in its
    /// place (in `repl`).
    fn resend(&mut self, item: u64, resent: Resent) {
        // The first message of a conversation that was handed over holds the
        // report the agent goes on from. The new one keeps it.
        self.cut_report = (resent.index == 0)
            .then(|| self.conversation_task())
            .flatten()
            .and_then(|task| task.handovers.last())
            .map(|handover| handover.report.clone());
        self.feed.truncate(item);
        // What the user typed during the turns cut goes with them.
        self.unread.clear();
        self.edited = Some(resent);
    }

    /// The user's message at `index` of the agent's conversation, as they
    /// sent it, its files' block before its words ([`remote::as_sent`]).
    fn sent_at(&self, index: usize) -> Option<String> {
        self.turn_text(index)
            .map(|text| remote::as_sent(&text).to_string())
    }

    /// The text of the user's turn at `index` of the agent's conversation,
    /// as the agent read it.
    fn turn_text(&self, index: usize) -> Option<String> {
        let task = self.conversation_task()?;
        task.user_turns()
            .into_iter()
            .find(|turn| turn.index == index)
            .map(|turn| turn.text)
    }

    /// Where the user's message `item` is in the agent's conversation now
    /// (else why it isn't, for a message to be `done`, as "edited").
    fn message_at(&self, item: u64, done: &str) -> Result<usize, String> {
        let gone = "The agent's conversation no longer has this message (it was handed over or compacted since, or it is another conversation's). Choose a later message, or start a new conversation.";
        let Some(item) = self
            .feed
            .main_item(item)
            .filter(|item| item.kind == remote::Kind::User)
        else {
            return Err(format!("This message can't be {done}."));
        };
        let (index, words) = match item.message_index {
            Some(index) => (index, item.text),
            // A message that started a turn of an earlier conversation.
            None if item.delivery == Some(Delivery::Turn) => return Err(gone.into()),
            None => return Err(format!("This message can't be {done}.")),
        };
        let there = self.conversation_task().is_some_and(|task| {
            task.user_turns().into_iter().any(|turn| {
                turn.index == index
                    && turn.kind != arko_agents::UserTurnKind::ContextUpdate
                    && remote::shown_words(&turn.text) == words.trim()
            })
        });
        if there { Ok(index) } else { Err(gone.into()) }
    }

    /// The latest run of the conversation the session is in, once it
    /// started.
    pub(crate) fn conversation_result(&self) -> Option<&AgentResult> {
        match &self.conversation {
            Conversation::New => None,
            Conversation::Answered(result) => Some(result),
            Conversation::Stopped(run) => Some(&run.result),
        }
    }

    /// The task of the conversation the session is in, once it started.
    pub(crate) fn conversation_task(&self) -> Option<&arko_agents::Task> {
        self.conversation_result()?.task().ok()
    }

    /// A new session holding the conversation up to just before the user's
    /// message `before`, or all of it, giving its ID. It takes this session's
    /// settings, and its conversation from its seed when it opens (see
    /// `import_seed`). Before the conversation's first message, it keeps
    /// none of it but the report the conversation began from, if it was
    /// handed over. The branch's first message goes on from it.
    fn branch(&self, before: Option<u64>) -> Result<String, String> {
        // (Its workers stay here, because the branch's conversation would speak of
        // workers it doesn't have.)
        if let Some(crew) = &self.crew
            && let Some(worker) = crew.running().first()
        {
            return Err(format!(
                "{worker} is running. Wait for the workers or stop them first."
            ));
        }
        let task = self
            .conversation_result()
            .ok_or(crate::sessions::NO_CONVERSATION)?
            .task()
            .map_err(|error| {
                format!(
                    "Couldn't branch because the conversation's messages can't be read ({error})."
                )
            })?;
        let index = match before {
            Some(item) => self.message_at(item, "branched from")?,
            None => task.conversation.messages.len(),
        };
        let title = lock(&self.gauges.title).clone();
        crate::sessions::write_branch(
            &self.root,
            &self.session,
            &self.settings,
            &title,
            task,
            index,
        )
    }

    /// A branch's first opening, meaning its conversation, from its seed, becomes
    /// its main agent's run, saved in a checkpoint (then the seed goes). Returns
    /// whether a seed was imported.
    pub(crate) async fn import_seed(&mut self) -> Result<bool, String> {
        let seed = self.session.dir.join(crate::session::SEED_FILE);
        if !seed.exists() {
            return Ok(false);
        }
        if self.session.latest_checkpoint().is_some() {
            // Saved already, because the checkpoint has it.
            let _ = std::fs::remove_file(&seed);
            return Ok(false);
        }
        let unreadable =
            |error: String| format!("could not read the branch's conversation ({error})");
        let text = std::fs::read_to_string(&seed).map_err(|error| unreadable(error.to_string()))?;
        let task: arko_agents::Task =
            serde_json::from_str(&text).map_err(|error| unreadable(error.to_string()))?;
        let workflow = self.workflow().clone();
        let result = workflow
            .import_agent_run(MAIN, task)
            .map_err(|error| error.to_string())?;
        workflow
            .checkpoint()
            .await
            .map_err(|error| format!("could not save the branch ({error})"))?;
        let _ = std::fs::remove_file(&seed);
        self.conversation = Conversation::Answered(result);
        self.track_conversations();
        Ok(true)
    }

    /// Keeps the main agent's prompt cache warm, out of band where the
    /// provider allows, else with a short message and its reply (in
    /// `repl`).
    async fn refresh_cache(&mut self) -> Result<crate::engine::Refreshed, String> {
        let refreshed = Box::pin(self.refresh_out_of_band(false)).await;
        self.save_keep_warm();
        match refreshed? {
            Some(usage) => Ok(crate::engine::Refreshed::OutOfBand {
                read: usage.cached_tokens.unwrap_or(0),
                written: usage.cache_write_tokens.unwrap_or(0),
                cost: usage.billed(),
            }),
            None => {
                self.refresh_turn = true;
                Ok(crate::engine::Refreshed::Message)
            }
        }
    }

    /// Refreshes the main agent's prompt cache out of band, and returns the
    /// refresh's usage, or `None` where the provider takes no such refresh.
    /// One keep-warm sent (`own`) starts no idle stretch.
    pub(crate) async fn refresh_out_of_band(
        &mut self,
        own: bool,
    ) -> Result<Option<arko_ai::UsageInfo>, String> {
        if !self.next_message_reuses_cache() {
            return Err("Your next message makes a new prompt cache.".into());
        }
        let result = match &self.conversation {
            Conversation::New => {
                return Err("There is no conversation to keep warm yet.".into());
            }
            Conversation::Answered(result) => result.clone(),
            Conversation::Stopped(run) => run.result.clone(),
        };
        let workflow = self.workflow().clone();
        // The cache lasts from the request's start, as a turn's does.
        let started = crate::keep_warm::Moment::now();
        // (Boxed, because the session's loop would hold it on its stack.)
        match Box::pin(workflow.refresh_prompt_cache(&result)).await {
            Ok(refresh) => {
                let usage = refresh.usage;
                let (read, written) = (
                    usage.cached_tokens.unwrap_or(0),
                    usage.cache_write_tokens.unwrap_or(0),
                );
                let kept = {
                    let mut stats = lock(&self.stats);
                    stats.cache_refreshed_at = Some(started.at);
                    stats.cache_seen = Some(started.seen);
                    if !own {
                        stats.keep_warm.requested(started);
                    }
                    stats.cache_use = Some((read, written));
                    stats
                        .cache_memory
                        .clone()
                        .zip(stats.cache_entry(result.agent_run_id))
                };
                // For a resume.
                if let Some((memory, entry)) = kept {
                    memory.put(entry);
                }
                self.tell_monitors_of_the_cache();
                self.gauges.touch();
                Ok(Some(usage))
            }
            Err(WorkflowError::Agent(arko_agents::ArkoAgentsError::LLM(
                arko_ai::Error::UnsupportedFeature(_),
            ))) => Ok(None),
            Err(error) => Err(format!("The cache wasn't refreshed ({error})")),
        }
    }

    /// The user's latest message sent again, as the agent read it, its
    /// files and images too. Its turn's reply and what followed are cut, and
    /// a new reply comes.
    fn regenerate(&mut self) -> Result<(), String> {
        let Some(item) = self.feed.last_turn_message() else {
            return Err("There is no message to send again.".into());
        };
        self.workers_stopped()?;
        let index = self.message_at(item.id, "sent again")?;
        // Its images go again, as the conversation has them.
        let mut images: Vec<arko_ai::Image> = self
            .conversation_task()
            .and_then(|task| task.conversation.messages.get(index))
            .map(|message| {
                message
                    .content
                    .iter()
                    .filter_map(arko_ai::Content::as_image)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        let (read, files) = self
            .sent_at(index)
            .and_then(|sent| crate::attachments::resent(&sent, &item.text, true))
            .map_or((None, Vec::new()), |(read, files)| (Some(read), files));
        // Only its own, after those of the notes it carried, which don't go
        // again.
        if let Some(text) = self.turn_text(index) {
            images = images.split_off(remote::notes_images(&text, images.len()));
        }
        self.resend(
            item.id,
            Resent {
                index,
                text: item.text.clone(),
                read,
                files,
            },
        );
        self.pending_images = images;
        self.pending_refs = item.images;
        Ok(())
    }

    /// Whether a saved conversation of the main agent may be of the other
    /// mode, so that its next message goes on with the session's
    /// configuration (`continue_options`), which holds in a chat and in a session that
    /// switched between Chat and Agent or was branched from one. (Every saved
    /// conversation resumes with its own configuration, and new ones take
    /// the session's now.)
    pub(crate) fn keeps_run_configs(&self) -> bool {
        self.settings.mode == Mode::Chat
            || self.settings.switched_mode
            || self.settings.branched_from.is_some()
    }

    /// The chat's instructions from the user, from its first message, or
    /// else from its next new conversation (the one it is in keeps its
    /// own).
    fn set_chat_instructions(&mut self, text: Option<String>) -> Result<(), String> {
        if self.settings.mode != Mode::Chat {
            return Err("This session isn't a chat.".into());
        }
        let text = text.filter(|text| !text.trim().is_empty());
        if text == self.settings.chat_instructions {
            return Ok(());
        }
        let mut settings = self.settings.clone();
        settings.chat_instructions = text;
        if !self.conversation_started() {
            return self.rebuild_agents(settings);
        }
        let setup = self.providers.clone();
        let (main_config, worker_config) = self.agent_configs(&settings, &setup)?;
        self.settings = settings;
        self.main_config = main_config;
        self.worker_config = worker_config;
        self.save_session();
        self.reopen_workflow()?;
        self.publish_details();
        self.say(
            Level::Info,
            "The chat's instructions changed. Its next new conversation takes them (/new).",
        );
        Ok(())
    }

    /// The workflow again, from its latest checkpoint, with the agents'
    /// configurations now (between turns). The conversations go on where
    /// they are.
    pub(crate) fn reopen_workflow(&mut self) -> Result<(), String> {
        // As it is now, because `/new` may have left the conversation it was
        // in. (A conversation whose run failed stays current, so the next
        // message starts it over in its place.)
        let new = self.conversations.current.is_none();
        self.save_conversations();
        self.open(self.session.latest_checkpoint().is_some())?;
        if new {
            self.conversations.current = None;
            self.conversation = Conversation::New;
        }
        self.start_new_workers();
        self.publish_conversations();
        Ok(())
    }

    /// The current conversation as the session saved it, for an export
    /// ([`crate::engine::Request::ExportConversation`]). Refused while
    /// something can still add to it, meaning a turn, or input waiting (`busy`),
    /// what the user typed during the last turn, or the workers' news.
    /// Between turns the run's result is saved before the turn ends, so
    /// what was saved is all of it.
    async fn export_conversation(
        &self,
        busy: bool,
    ) -> Result<crate::sessions::SavedConversation, String> {
        if busy {
            return Err("Export after the reply finishes.".into());
        }
        if !self.unread.is_empty() {
            return Err(
                "What you typed during the last reply hasn't reached the agent yet. Export after your next message."
                    .into(),
            );
        }
        if self.crew.as_ref().is_some_and(|crew| crew.has_mail()) {
            return Err("Export after the agent replies to the workers' news.".into());
        }
        let session = self.session.clone();
        tokio::task::spawn_blocking(move || crate::sessions::conversation_of(&session, None))
            .await
            .map_err(|error| format!("The saved conversation can't be read ({error})."))?
    }

    /// Makes the session a chat or an agent's (`to`), working in
    /// `workspace`. Refused, saying why, while workers run or their news
    /// waits, and (to Chat) while jobs run. The session then closes, to be
    /// opened again in its new mode, and its next message reconfigures the
    /// conversation (see `turn`).
    fn switch_mode(&mut self, to: Mode, workspace: Option<PathBuf>) -> Result<(), String> {
        if to == self.settings.mode {
            return Ok(());
        }
        // (They go with the next message, which a session opened again
        // wouldn't know of.)
        if !self.unread.is_empty() {
            return Err(
                "What you typed during the last turn hasn't reached the agent yet. Send a message first."
                    .into(),
            );
        }
        if let Some(crew) = &self.crew {
            let running = crew.running();
            match running.as_slice() {
                [] => {}
                [one] => {
                    return Err(format!("{one} is running. Wait for it or stop it first."));
                }
                many => {
                    return Err(format!(
                        "{} workers are running. Wait for them or stop them first.",
                        many.len()
                    ));
                }
            }
            if crew.has_mail() {
                return Err(
                    "The workers' news hasn't reached the agent yet. Send a message first.".into(),
                );
            }
        }
        let jobs = self.background.jobs();
        if to == Mode::Chat && !jobs.is_empty() {
            return Err(format!(
                "{} running in the background. Wait for {} or stop {} first.",
                if jobs.len() == 1 {
                    "A job is".to_string()
                } else {
                    format!("{} jobs are", jobs.len())
                },
                if jobs.len() == 1 { "it" } else { "them" },
                if jobs.len() == 1 { "it" } else { "them" },
            ));
        }
        let mut settings = self.settings.clone();
        if to == Mode::Agent {
            // A chat that never was an agent's works in its session's folder.
            let folder = match workspace {
                Some(folder) => folder,
                None if settings.workspace != self.session.dir => settings.workspace.clone(),
                None => return Err("An agent needs a folder to work in.".into()),
            };
            let folder = std::path::absolute(&folder).map_err(|error| error.to_string())?;
            let folder = arko_agents::utils::normalize_path(&folder);
            if !folder.is_dir() {
                return Err(format!("{} is not a folder.", folder.display()));
            }
            // (A Claude Code conversation moves too, because Claude Code resumes it
            // in the folder it started in, with this one added.)
            settings.workspace = folder;
            if settings.max_workers == 0 {
                settings.max_workers = crate::agents::NO_LIMIT;
                settings.worker_project_instructions = true;
                settings.project_instructions = Default::default();
            }
        }
        settings.mode = to;
        settings.switched_mode = true;
        // The agents can be built in the new mode.
        let setup = self.providers.clone();
        self.agent_configs(&settings, &setup)?;
        self.session
            .save_settings(&settings)
            .map_err(|error| format!("could not save the session ({error})"))?;
        self.settings = settings;
        self.publish_cache_route();
        self.say(
            Level::Info,
            &match to {
                Mode::Chat => {
                    "Switched to Chat. From the next message, the agent has no tools.".to_string()
                }
                Mode::Agent => format!(
                    "Switched to Agent in {}. From the next message, the agent has its tools.",
                    self.settings.workspace.display()
                ),
            },
        );
        self.reopen = true;
        Ok(())
    }

    /// The session's name, as the status gives it, meaning the one the user gave
    /// it, else its current conversation's, else its first message's start.
    pub(crate) fn publish_title(&self) {
        let title = crate::sessions::title(&self.session, &self.conversations, &self.settings);
        *lock(&self.gauges.title) = title;
        self.gauges.touch();
    }

    /// The images a message sends, checked for the main agent's model,
    /// kept for the transcript, and pending for the message's turn or note.
    pub(crate) fn attach(&mut self, attachments: Vec<ui::Attachment>) -> Result<(), String> {
        self.pending_images.clear();
        self.pending_refs.clear();
        let model = &self.main_config.llm_config.model;
        let mut images = Vec::new();
        for attachment in &attachments {
            let image = arko_ai::Image::from_bytes(&attachment.bytes, &attachment.mime);
            if let Some(why) = model.image_refusal(&image) {
                return Err(format!(
                    "The message wasn't sent ({why}). Send it without images, or switch to a model that takes them."
                ));
            }
            images.push(image);
        }
        for attachment in attachments {
            let label = attachment.name.as_deref().unwrap_or("image");
            let shown = self.images.add(attachment.bytes, &attachment.mime, label);
            self.pending_refs.push(shown);
        }
        self.pending_images = images;
        Ok(())
    }

    /// `/message WORKER TEXT` means the user's message goes to the worker as its
    /// lead's would, and the lead gets a copy with its next news when
    /// `/message-copies` is on. It went once the worker has it, which
    /// `reply` says. `confirmed` says the user agreed, as they sent it, to
    /// continue a worker whose prompt cache expired.
    pub(crate) fn message_command(
        &mut self,
        argument: &str,
        source: Source,
        reply: &mut Reply,
        confirmed: bool,
    ) {
        let (to, text) = argument
            .split_once(char::is_whitespace)
            .map_or((argument, ""), |(to, text)| (to, text.trim()));
        if text.is_empty() {
            let words =
                "/message takes a worker and the message, such as /message r1 Check the tests too.";
            if !reply.refuse(RefusalKind::UnknownCommand, words) {
                self.say(Level::Warn, words);
            }
            return;
        }
        // Continuing a worker whose prompt cache expired re-reads its whole
        // conversation, so Arko says what that costs first. It asks too for
        // a worker an older Arko saved, whose cache isn't known. A client that
        // waits for the verdict asks the user, and sends it again confirmed.
        // At the line prompt, which has no question to ask, the same
        // `/message` again continues it. That is only for sends without a
        // verdict to come, so a warning there confirms nothing for another
        // client.
        let now = chrono::Utc::now();
        let asked = (to.trim().to_ascii_lowercase(), text.to_string());
        if let Some(cache) = self.crew.as_ref().and_then(|crew| crew.cache_state(to))
            && cache.asks(now)
            && !confirmed
            && (reply.tracked() || self.continue_asked.take() != Some(asked.clone()))
        {
            let warning = cache.warning(now);
            let uncached = RefusalKind::Uncached {
                worker: to.trim().to_string(),
            };
            if !reply.refuse_unless(uncached, &warning, Some(Confirm::ContinueUncached)) {
                self.continue_asked = Some(asked);
                self.say(
                    Level::Warn,
                    &format!("{warning} The same /message again continues it."),
                );
            }
            return;
        }
        let sent = match &self.crew {
            Some(crew) => crew.message(to, text, self.settings.message_copies),
            None => Err("this session has no workers".to_string()),
        };
        match sent {
            Ok(id) => {
                let item = self.feed.to_worker(&id, text, source);
                self.output
                    .echo(&self.output.dim(&format!("  ✉ sent to {id}")));
                reply.accept(Delivery::Command, Some(item));
            }
            Err(why) => {
                // (The model's advice after the reason isn't the user's.)
                let why = why.split("; ").next().unwrap_or_default();
                let words = format!("The message didn't reach {to} ({why}).");
                if !reply.refuse(RefusalKind::Undelivered, &words) {
                    self.say(Level::Warn, &format!("{words} It said “{text}”."));
                }
            }
        }
    }

    /// Posts what the user sent as `note` to `workflow`'s note board, once
    /// under `id` when given ([`Workflow::post_note_once`]).
    pub(crate) fn post_users_note(
        &self,
        workflow: &Workflow,
        id: Option<uuid::Uuid>,
        note: Note,
    ) -> Result<arko_workflows::notes::PostedNote, WorkflowError> {
        #[cfg(test)]
        if self.notes_refused {
            return Err(WorkflowError::Channel("the note board is closed".into()));
        }
        match id {
            Some(id) => workflow.post_note_once(id, note),
            None => workflow.post_note(note),
        }
    }

    /// `/handover` means the main agent hands over at its next step, or when
    /// its next turn starts. In Claude Code, Claude Code compacts its
    /// conversation then instead.
    pub(crate) fn handover_command(&mut self) {
        let compacts = self.handover.compacts();
        let Some(asked) = self.ask_handover() else {
            let text = if compacts {
                "There is no conversation to compact. Your next message starts a new one."
            } else {
                "There is no conversation to hand over. Your next message starts a new one."
            };
            self.mirrored(|harness| harness.output.line(text));
            return;
        };
        self.mirrored(|harness| harness.output.line(handover_text(asked, compacts)));
    }

    /// Shows or changes the main, workers', model or worker handover size.
    pub(crate) fn handover_at_command(&mut self, argument: &str) {
        use handover::Whose;

        let (whose, size) = handover::whose(argument);
        let workers = self.has_workers();
        if matches!(whose, Whose::Workers | Whose::Named(_)) && !workers {
            self.mirrored(|harness| {
                harness.output.line(&harness.output.error(
                    "This session has no workers (it started with --workers 0, or with the old worker tools).",
                ))
            });
            return;
        }
        if let Whose::Named(name) = whose {
            match self.named_handover_at(name, size) {
                Ok(text) => self.mirrored(|harness| harness.output.line(&text)),
                Err(error) => {
                    self.mirrored(|harness| harness.output.line(&harness.output.error(&error)))
                }
            }
            return;
        }
        if size.is_empty() {
            let text = self.handover_at_text(whose);
            self.mirrored(|harness| harness.output.line(&text));
            return;
        }
        let tokens = match handover::parse_group_size(whose, size) {
            Ok(tokens) => tokens,
            Err(error) => {
                self.mirrored(|harness| harness.output.line(&harness.output.error(&error)));
                return;
            }
        };
        let mut lines = Vec::new();
        if whose != handover::Whose::Workers {
            let set = self.set_handover_at(tokens);
            lines.extend(self.handover_set_lines(tokens, set));
        }
        if whose != handover::Whose::Main && workers {
            self.set_workers_handover_at(tokens);
            lines.push(self.workers_handover_text(Some(tokens)));
        }
        self.mirrored(|harness| {
            for line in &lines {
                harness.output.line(line);
            }
        });
    }

    /// Shows or changes the context window of an OpenAI model on the ChatGPT
    /// login (`/context-window [MODEL] [SIZE|max|default]`), for every
    /// session. A size alone is the main agent's model's.
    pub(crate) fn context_window_command(&mut self, argument: &str) {
        match self.context_window_lines(argument) {
            Ok(lines) => self.mirrored(|harness| {
                for line in &lines {
                    harness.output.line(line);
                }
            }),
            Err(error) => {
                self.mirrored(|harness| harness.output.line(&harness.output.error(&error)))
            }
        }
    }

    fn context_window_lines(&mut self, argument: &str) -> Result<Vec<String>, String> {
        let argument = argument.trim();
        if argument.is_empty() {
            return Ok(self.context_windows_text());
        }
        let (first, rest) = argument
            .split_once(char::is_whitespace)
            .map_or((argument, ""), |(first, rest)| (first, rest.trim()));
        let is_size = |text: &str| {
            matches!(text.to_ascii_lowercase().as_str(), "default" | "max")
                || handover::parse_tokens(text).is_ok()
        };
        let (model, size) = if rest.is_empty() && is_size(first) {
            (self.main_config.llm_config.model.clone(), first)
        } else {
            let model = providers::resolve_model(first)
                .map_err(|error| providers::briefly(&error).to_string())?;
            (model, rest)
        };
        let window = context_window::raisable(&model)?;
        let way = self.providers.openai_auth.clone();
        let windows = way.windows();
        if size.is_empty() {
            return Ok(vec![context_window::describe(&model, window, windows)]);
        }
        let (tokens, held) = context_window::parse(&model, window, size)?;
        let (root, id) = (self.root.clone(), model.id.clone());
        crate::blocking(move || context_window::save(&root, &id, tokens))?;
        // The agents whose size is their model's default go by the window
        // from their next step (`handover::automatic`). A size the user set
        // stays, up to what the window leaves room for.
        let before = self.handover.at();
        windows.set(&model.id, tokens);
        self.handover.rewindow();
        let chatgpt = way.get() == Some(providers::OpenAiAuth::ChatGpt);
        {
            let mut stats = lock(&self.stats);
            if stats.main_model.as_deref() == Some(model.id.as_str()) {
                stats.context_window = windows.effective_max_input_tokens(&model, chatgpt);
            }
        }
        let name = handover::worker_model_label(&model);
        let now = handover::shown(windows.window(&model.id));
        let mut lines = vec![match (tokens, held) {
            (_, true) => format!(
                "{name}'s context window on the ChatGPT login is now {now}, the most it takes, for every session."
            ),
            (Some(_), false) => format!(
                "{name}'s context window on the ChatGPT login is now {now}, for every session."
            ),
            (None, _) => format!(
                "{name}'s context window on the ChatGPT login is back to its default, {now}, for every session."
            ),
        }];
        if !chatgpt {
            lines.push("It applies on the ChatGPT login, which this session doesn't use.".into());
        }
        let after = self.handover.at();
        if after != before {
            lines.extend(self.handover_set_lines(after, after));
        }
        if chatgpt && let Some(most) = agents::max_handover(&model, way.get(), windows) {
            lines.push(format!(
                "/handover-at takes up to {} on it.",
                handover::shown(most)
            ));
        }
        Ok(lines)
    }

    /// What `/context-window` says on its own, meaning the main agent's
    /// model's window and every window raised.
    fn context_windows_text(&self) -> Vec<String> {
        let windows = self.providers.openai_auth.windows();
        let main = &self.main_config.llm_config.model;
        let mut lines = Vec::new();
        if let Ok(window) = context_window::raisable(main) {
            lines.push(context_window::describe(main, window, windows));
        }
        for id in windows.all().into_keys().filter(|id| *id != main.id) {
            if let Ok(model) = providers::resolve_model(&id)
                && let Ok(window) = context_window::raisable(&model)
            {
                lines.push(context_window::describe(&model, window, windows));
            }
        }
        lines.push(match lines.is_empty() {
            true => "/context-window MODEL SIZE raises the context window of an OpenAI model on the ChatGPT login, for every session.".into(),
            false => "/context-window [MODEL] SIZE|max|default changes one, for every session.".into(),
        });
        lines
    }

    /// What `/handover-at` says of `whose` sizes, with how to change them.
    fn handover_at_text(&self, whose: handover::Whose<'_>) -> String {
        let compacts = self.handover.compacts();
        let mut parts = Vec::new();
        if whose != handover::Whose::Workers {
            let mut text = if compacts {
                format!(
                    "Claude Code compacts the main agent's conversation at {} tokens of input",
                    handover::shown(self.handover.at())
                )
            } else {
                format!(
                    "The main agent hands over at {} tokens of input",
                    handover::shown(self.handover.at())
                )
            };
            if let Some(input) = self.handover.input() {
                text.push_str(&format!(
                    " (its latest request was {})",
                    handover::about(input)
                ));
            }
            parts.push(format!("{text}."));
        }
        let workers = self.has_workers();
        if whose != handover::Whose::Main && workers {
            parts.push(self.workers_handover_text(None));
        }
        let sizes = if workers {
            "/handover-at [main|workers|MODEL|WORKER] 200k sets another size"
        } else {
            "/handover-at 200k sets another size"
        };
        let now = if compacts {
            "/handover compacts now"
        } else {
            "/handover hands over now"
        };
        parts.push(format!("{sizes}, and {now}."));
        parts.join(
            if self.settings.worker_sizes.models.is_empty()
                && self.settings.worker_sizes.runs.is_empty()
            {
                " "
            } else {
                "\n"
            },
        )
    }

    /// The size new workers on the session's worker model go by.
    fn new_workers_handover_at(&self) -> Option<usize> {
        self.handover.new_worker_at(
            &self.worker_config.llm_config.model,
            self.worker_config
                .handover
                .as_ref()
                .and_then(|size| size.at_input_tokens),
        )
    }

    /// The group's size for the settings control, capped on the session's worker model.
    fn workers_group_handover_at(&self) -> Option<usize> {
        self.handover.worker_group_at(
            &self.worker_config.llm_config.model,
            self.worker_config
                .handover
                .as_ref()
                .and_then(|handover| handover.at_input_tokens),
        )
    }

    /// Shows a model or worker's size after applying any change.
    fn named_handover_at(&mut self, name: &str, size: &str) -> Result<String, String> {
        if handover::is_worker_name(name) {
            let run = self
                .workflow
                .as_ref()
                .into_iter()
                .flat_map(|workflow| workflow.subagents())
                .find(|run| run.handle.eq_ignore_ascii_case(name))
                .ok_or_else(|| format!("There is no worker {name}. /workers lists them."))?;
            if !size.is_empty() {
                handover::set_size(&mut self.settings.worker_sizes.runs, run.run_id, size)?;
                self.save_scoped_handover_sizes();
            }
            Ok(self.worker_size_text(&run.handle, run.run_id))
        } else {
            let model = providers::resolve_model(name)
                .map_err(|error| providers::briefly(&error).to_string())?;
            let key = handover::worker_model_key(&model);
            let model = if key != providers::model_name(&model) {
                providers::resolve_model(&key)?
            } else {
                model
            };
            if !size.is_empty() {
                handover::set_size(&mut self.settings.worker_sizes.models, key, size)?;
                self.save_scoped_handover_sizes();
            }
            Ok(self.model_size_text(&model))
        }
    }

    fn save_scoped_handover_sizes(&self) {
        self.handover.set_worker_sizes(&self.settings.worker_sizes);
        if let Err(error) = self.session.save_settings(&self.settings) {
            self.say(
                Level::Error,
                &format!("Couldn't save the session's settings ({error})."),
            );
        }
    }

    fn model_size_text(&self, model: &arko_ai::Model) -> String {
        let key = handover::worker_model_key(model);
        let name = handover::worker_model_label(model);
        let (configured, compacts) =
            if key == handover::worker_model_key(&self.worker_config.llm_config.model) {
                (
                    self.worker_config
                        .handover
                        .as_ref()
                        .and_then(|size| size.at_input_tokens),
                    agents::compacts(&self.worker_config),
                )
            } else {
                (
                    Some(agents::configured_handover(
                        model,
                        self.providers.openai_auth.get(),
                    )),
                    model.provider == arko_ai::Provider::ClaudeCode && !self.settings.cc_handover,
                )
            };
        let asked = self.settings.worker_sizes.models.get(&key).copied();
        let cap_choice = asked.or(self.handover.workers_at());
        let effective = self.handover.new_worker_at(model, configured);
        let subject = if compacts {
            format!("Claude Code compacts conversations on {name}")
        } else {
            format!("Workers on {name} hand over")
        };
        let inherited = cap_choice.is_none().then_some("their model's default");
        effective.map_or_else(
            || format!("Workers on {name} have no handover size set."),
            |size| handover::size_text(&subject, size, cap_choice, "their", inherited),
        )
    }

    fn worker_size_text(&self, handle: &str, id: uuid::Uuid) -> String {
        let setup = self.crew.as_ref().and_then(|crew| crew.run_model(id));
        let (model, config, compacts) = match &setup {
            Some(setup) => (
                &setup.llm_config.model,
                setup.handover.as_ref(),
                setup.compacts(),
            ),
            None => (
                &self.worker_config.llm_config.model,
                self.worker_config.handover.as_ref(),
                agents::compacts(&self.worker_config),
            ),
        };
        let configured = config.and_then(|size| size.at_input_tokens);
        let asked = self.settings.worker_sizes.runs.get(&id).copied();
        let model_size = self
            .settings
            .worker_sizes
            .models
            .get(&handover::worker_model_key(model))
            .copied();
        let cap_choice = asked.or(model_size).or(self.handover.workers_at());
        let effective = self.handover.worker_at(model, configured, Some(id));
        let subject = if compacts {
            format!("Claude Code compacts {handle}'s conversation")
        } else {
            format!("{handle} hands over")
        };
        let inherited = match (asked, model_size, cap_choice) {
            (None, Some(_), _) => Some(format!("{}'s size", handover::worker_model_label(model))),
            (_, _, None) => Some("its model's default".to_string()),
            _ => None,
        };
        effective.map_or_else(
            || format!("{handle} has no handover size set."),
            |size| handover::size_text(&subject, size, cap_choice, "its", inherited.as_deref()),
        )
    }

    fn worker_size_lines(&self) -> Vec<String> {
        let sizes = &self.settings.worker_sizes;
        let models = sizes.models.keys().filter_map(|name| {
            let model = providers::resolve_model(name).ok()?;
            Some(self.model_size_text(&model))
        });
        let workers = self
            .workflow
            .as_ref()
            .into_iter()
            .flat_map(|workflow| workflow.subagents())
            .filter(|run| sizes.runs.contains_key(&run.run_id))
            .map(|run| self.worker_size_text(&run.handle, run.run_id));
        models.chain(workers).collect()
    }

    /// What the user is told of the workers' size, meaning `set` just now, or (with
    /// `None`) as it is. The models of the workers that go by less (theirs
    /// leave less room) are named.
    pub(crate) fn workers_handover_text(&self, set: Option<usize>) -> String {
        let all = self.workers_group_size_text(set);
        std::iter::once(all)
            .chain(self.worker_size_lines())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn workers_group_size_text(&self, set: Option<usize>) -> String {
        let compacts = agents::compacts(&self.worker_config);
        let verb = |size: usize| {
            let now = if set.is_some() { "now " } else { "" };
            if compacts {
                format!(
                    "Claude Code {now}compacts the workers' conversations at {} tokens of input",
                    handover::shown(size)
                )
            } else {
                format!(
                    "Workers {now}hand over at {} tokens of input",
                    handover::shown(size)
                )
            }
        };
        let Some(asked) = set.or(self.handover.workers_at()) else {
            // As each worker's model says, by default.
            let configured = self
                .worker_config
                .handover
                .as_ref()
                .and_then(|size| size.at_input_tokens)
                .unwrap_or(self.settings.handover_at);
            let size = self
                .handover
                .worker_most(&self.worker_config.llm_config.model)
                .map_or(configured, |most| configured.min(most));
            return format!("{}, their model's default.", verb(size));
        };
        // New workers' model first, then those of the workers started.
        let mut models = vec![self.worker_config.llm_config.model.clone()];
        if let Some(crew) = &self.crew {
            for model in crew.run_models() {
                if !models
                    .iter()
                    .any(|known| known.id == model.id && known.provider == model.provider)
                {
                    models.push(model);
                }
            }
        }
        models.retain(|model| {
            !self
                .settings
                .worker_sizes
                .models
                .contains_key(&handover::worker_model_key(model))
        });
        if models.is_empty() {
            let now = if set.is_some() { "now " } else { "" };
            return format!(
                "Other workers {now}hand over at {} tokens of input.",
                handover::shown(asked)
            );
        }
        let capped: Vec<(String, usize)> = models
            .iter()
            .filter_map(|model| {
                let most = self.handover.worker_most(model)?;
                (most < asked).then(|| (providers::model_name(model), most))
            })
            .collect();
        let running = set.is_some()
            && self
                .crew
                .as_ref()
                .is_some_and(|crew| !crew.running().is_empty());
        let since = if running {
            ", those running from their next step"
        } else {
            ""
        };
        if capped.len() == models.len() && capped.iter().all(|(_, most)| *most == capped[0].1) {
            return format!(
                "{}{since}, the largest size Arko allows for their model.",
                verb(capped[0].1)
            );
        }
        let mut text = format!("{}{since}.", verb(asked));
        for (name, most) in capped {
            text.push_str(&format!(
                " Those on {name} go by {}, the largest size Arko allows for that model.",
                handover::shown(most)
            ));
        }
        text
    }

    /// Asks the main agent for a handover, at its next step while it
    /// works, else as its next turn starts. `None` when there is no
    /// conversation to hand over.
    pub(crate) fn ask_handover(&self) -> Option<handover::Asked> {
        if self.feed.activity().working {
            return Some(self.handover.ask_now());
        }
        let run = match &self.conversation {
            Conversation::New => return None,
            Conversation::Answered(result) => result.agent_run_id,
            Conversation::Stopped(run) => run.result.agent_run_id,
        };
        Some(self.handover.ask_next(run))
    }

    /// `--handover-at` when resuming sets the size the main agent and the
    /// workers hand over at from now on.
    pub(crate) fn handover_at_start(&mut self, tokens: usize) {
        let set = self.set_handover_at(tokens);
        let mut lines = self.handover_set_lines(tokens, set);
        if self.has_workers() {
            self.set_workers_handover_at(tokens);
            lines.push(self.workers_handover_text(Some(tokens)));
        }
        for line in lines {
            self.say(Level::Info, &line);
        }
    }

    /// The workers' handover size when resuming (`Options::workers_handover_at`).
    pub(crate) fn workers_handover_at_start(&mut self, tokens: usize) {
        if self.has_workers() {
            self.set_workers_handover_at(tokens);
            let line = self.workers_handover_text(Some(tokens));
            self.say(Level::Info, &line);
        }
    }

    /// Sets the size the workers hand over at, larger or smaller, each up
    /// to what its own model leaves room for, and keeps it in the session.
    pub(crate) fn set_workers_handover_at(&mut self, tokens: usize) {
        self.handover.set_workers_at(tokens);
        self.settings.workers_handover_at = Some(tokens);
        if let Err(error) = self.session.save_settings(&self.settings) {
            self.say(
                Level::Error,
                &format!("Couldn't save the session's settings ({error})."),
            );
        }
    }

    /// Sets the size the main agent hands over at, larger or smaller, up to
    /// the largest its model leaves room for, and keeps it in the session.
    /// Returns the size set.
    pub(crate) fn set_handover_at(&mut self, tokens: usize) -> usize {
        let set = self.handover.set_at(tokens);
        self.settings.main_handover_at = Some(set);
        if let Err(error) = self.session.save_settings(&self.settings) {
            self.say(
                Level::Error,
                &format!("Couldn't save the session's settings ({error})."),
            );
        }
        set
    }

    /// What the user is told when `tokens` was asked for and `set` set.
    /// It asks for the handover when the main agent's context is over it.
    pub(crate) fn handover_set_lines(&self, tokens: usize, set: usize) -> Vec<String> {
        let compacts = self.handover.compacts();
        let shown = handover::shown(set);
        let mut lines = vec![match (set < tokens, compacts) {
            (true, false) => format!(
                "The main agent now hands over at {shown} tokens of input, the largest size Arko allows for its model."
            ),
            (true, true) => format!(
                "Claude Code now compacts the main agent's conversation at {shown} tokens of input, the largest size Arko allows for its model."
            ),
            (false, false) => {
                format!("The main agent now hands over at {shown} tokens of input.")
            }
            (false, true) => format!(
                "Claude Code now compacts the main agent's conversation at {shown} tokens of input."
            ),
        }];
        if let Some(input) = self.handover.input().filter(|input| *input >= set)
            && let Some(asked) = self.ask_handover()
        {
            lines.push(format!(
                "Its context ({}) is over that already. {}",
                handover::about(input),
                handover_text(asked, compacts)
            ));
        }
        lines
    }

    /// `/outside` says whether outside access is on, and `/outside on|off`
    /// turns it on or off.
    pub(crate) fn outside_command(&mut self, argument: &str) {
        let on = match outside::parse(argument) {
            Ok(Some(on)) => on,
            Ok(None) => {
                self.mirrored(|harness| harness.output.line(&harness.outside.describe()));
                return;
            }
            Err(error) => {
                self.mirrored(|harness| harness.output.line(&harness.output.error(&error)));
                return;
            }
        };
        let state = if on { "on" } else { "off" };
        if self.outside.is_on() == on {
            self.mirrored(|harness| {
                harness
                    .output
                    .line(&format!("Outside access is already {state}."))
            });
            return;
        }
        self.set_outside(on);
        self.mirrored(|harness| {
            let text = harness.outside.describe();
            harness
                .output
                .line(&if on { harness.output.warn(&text) } else { text })
        });
    }

    /// Outside access as the session starts. The agents' instructions
    /// leave it to a note. A new session started with it on says so, and
    /// `--allow-outside-workspace` (`flag`) turns it on in a resumed one.
    /// (The banner tells the user.)
    pub(crate) fn outside_at_start(&mut self, new: bool, flag: bool) {
        if new && self.outside.is_on() {
            self.tell_agents(&self.outside.note());
        } else if !new && flag {
            self.set_outside(true);
        }
    }

    /// Turns outside access on or off. The command guard, the file tools
    /// and new workers follow at once, the session keeps it, and the agents
    /// get a note. Returns whether it changed.
    pub(crate) fn set_outside(&mut self, on: bool) -> bool {
        if !self.outside.set(on) {
            return false;
        }
        self.settings.allow_outside_workspace = on;
        if let Err(error) = self.session.save_settings(&self.settings) {
            self.say(
                Level::Error,
                &format!("Couldn't save the session's settings ({error})."),
            );
        }
        self.tell_agents(&self.outside.note());
        true
    }

    /// A note to the agents from Arko. The running ones read it at their
    /// next step, and later runs (workers, conversations, handovers) in
    /// their first message.
    pub(crate) fn tell_agents(&self, text: &str) {
        if let Err(error) = self
            .workflow()
            .post_note(Note::new(text).source(NoteSource::Host))
        {
            self.say(
                Level::Error,
                &format!("Couldn't tell the agents ({error})."),
            );
        }
    }

    /// Turns Daybreak on or off (`/daybreak on|off`), or says whether it is
    /// on. The session's agents go by it from their next request, and the
    /// sessions opened from now on go by it too.
    pub(crate) fn daybreak_command(&mut self, argument: &str) {
        let daybreak = self.client.daybreak().clone();
        let on = match argument.trim().to_ascii_lowercase().as_str() {
            "" => {
                let text = if daybreak.enabled() {
                    "Daybreak is on. /daybreak off turns it off."
                } else {
                    "Daybreak is off. /daybreak on asks for it on the ChatGPT login."
                };
                self.mirrored(|harness| harness.output.line(text));
                return;
            }
            "on" => true,
            "off" => false,
            _ => {
                self.mirrored(|harness| {
                    harness
                        .output
                        .line(&harness.output.error("Give on or off."))
                });
                return;
            }
        };
        let root = self.root.clone();
        if let Err(error) = crate::blocking(move || crate::daybreak::save(&root, on)) {
            self.mirrored(|harness| harness.output.line(&harness.output.error(&error)));
            return;
        }
        daybreak.set_enabled(on);
        let mut text = if on {
            "Daybreak is on, in this session and the ones opened from now on, on the models that offer it.".to_string()
        } else {
            "Daybreak is off, in this session and the ones opened from now on.".to_string()
        };
        if self.providers.openai_auth.get() != Some(providers::OpenAiAuth::ChatGpt) {
            text.push_str(" It applies on the ChatGPT login, which this session doesn't use.");
        }
        self.mirrored(|harness| harness.output.line(&text));
        self.client.prefetch_daybreak_catalogs();
    }

    /// Goes by the Daybreak setting of Arko's folder, fetches the ChatGPT
    /// login's model catalog ahead of the first request, and says once of
    /// each model a request goes without Daybreak for, as its catalog
    /// didn't confirm it. The file is read, and the terminal written, off
    /// the runtime's threads.
    pub(crate) async fn daybreak_at_start(&self) {
        let root = self.root.clone();
        let on = tokio::task::spawn_blocking(move || crate::daybreak::read(&root))
            .await
            .unwrap_or(false);
        let daybreak = self.client.daybreak();
        daybreak.set_enabled(on);
        self.client.prefetch_daybreak_catalogs();
        let mut unconfirmed = daybreak.unconfirmed();
        let (feed, output) = (self.feed.clone(), self.output.clone());
        tokio::spawn(async move {
            while let Some(model) = unconfirmed.recv().await {
                let text = crate::daybreak::unconfirmed(&model);
                feed.notice(Level::Warn, &text);
                let output = output.clone();
                let _ = tokio::task::spawn_blocking(move || output.echo(&output.warn(&text))).await;
            }
        });
    }

    /// `/monitor-wakes` says how long after the user's last message a monitor's
    /// warning before it ends still wakes the agent, and with a time (or
    /// `always`, or `off`), sets it.
    pub(crate) fn monitor_wakes_command(&mut self, argument: &str) {
        let now = self.settings.monitor_wakes;
        if argument.is_empty() {
            let text = format!(
                "{} /monitor-wakes 30m, auto, always or off changes that.",
                now.sentence(self.monitor_window())
            );
            self.mirrored(|harness| harness.output.line(&text));
            return;
        }
        let wakes = match crate::monitors::parse_wakes(argument) {
            Ok(wakes) => wakes,
            Err(error) => {
                self.mirrored(|harness| harness.output.line(&harness.output.error(&error)));
                return;
            }
        };
        if wakes == now {
            let text = format!("No change. {}", wakes.sentence(self.monitor_window()));
            self.mirrored(|harness| harness.output.line(&text));
            return;
        }
        self.set_monitor_wakes(wakes);
        let text = wakes.sentence(self.monitor_window());
        self.mirrored(|harness| harness.output.line(&text));
    }

    /// Sets how long after the user's last message a monitor's warning still
    /// wakes the agent. The monitors follow at once, and the session keeps
    /// it.
    pub(crate) fn set_monitor_wakes(&mut self, wakes: crate::monitors::Wakes) {
        self.settings.monitor_wakes = wakes;
        *lock(&self.gauges.monitor_wakes) = wakes;
        self.tell_monitors_of_the_window();
        if let Err(error) = self.session.save_settings(&self.settings) {
            self.say(
                Level::Error,
                &format!("Couldn't save the session's settings ({error})."),
            );
        }
    }

    /// `/background-after` says when shell commands move to the background, and
    /// with a time (or `off`), sets it.
    pub(crate) fn background_after_command(&mut self, argument: &str) {
        let now = self.background.after().map_or(0, |after| after.as_secs());
        if argument.is_empty() {
            let mut text = background_after_text(now);
            text.push_str(if now == 0 {
                " /background-after 10m moves them after 10 minutes."
            } else {
                " /background-after off keeps them in the foreground."
            });
            self.mirrored(|harness| harness.output.line(&text));
            return;
        }
        let after = match shell::parse_background_after(argument) {
            Ok(after) => after,
            Err(error) => {
                self.mirrored(|harness| harness.output.line(&harness.output.error(&error)));
                return;
            }
        };
        if after == now {
            let text = format!("No change. {}", background_after_text(after));
            self.mirrored(|harness| harness.output.line(&text));
            return;
        }
        self.set_background_after(after);
        let text = background_after_text(after);
        self.mirrored(|harness| harness.output.line(&text));
    }

    /// Sets when shell commands move to the background. The commands
    /// started from now on follow, the session keeps it, and the agents get
    /// a note (their shell's description says what it was as Arko started).
    pub(crate) fn set_background_after(&mut self, after: u64) {
        self.background.set_after(after);
        self.settings.background_after = after;
        if let Err(error) = self.session.save_settings(&self.settings) {
            self.say(
                Level::Error,
                &format!("Couldn't save the session's settings ({error})."),
            );
        }
        let note = match after {
            0 => format!(
                "From now on, shell commands and other long calls no longer move to the background on their own. Each runs until it finishes or its time limit passes. A shell command's timeout_seconds now defaults to {}.",
                shell::default_timeout(0)
            ),
            after => format!(
                "From now on, a shell command still running after {} moves to the background, where it goes on as a job. The result gives its job ID and output so far, and a terminal update tells you when it finishes. timeout_seconds now defaults to {}. Other long calls (MCP tools, index_create) move after the same time, and their results reach you as notes.",
                shell::background_after_words(after),
                shell::default_timeout(after)
            ),
        };
        self.tell_agents(&note);
    }

    /// Whether `/exit` quits now (Ctrl+D and Ctrl+C twice are `/exit`
    /// too). The first one only warns of the workers running. Background
    /// jobs stop for good when Arko exits, so Arko quits only once every
    /// one running is among `agreed`, those the user agreed to stop (the
    /// full-screen view's popup's, or at the line prompt those its last
    /// warning named). Else it asks (the popup, or a warning) and stays. The
    /// check also readies the jobs for the exit, in one step, so none moves
    /// to the background after it. `None` means the user turned asking off.
    pub(crate) fn may_exit(&mut self, agreed: Option<Vec<uuid::Uuid>>) -> bool {
        let workers = self.crew.as_ref().map_or(0, |crew| crew.running().len());
        let warn_workers = workers > 0 && !self.exit_warned;
        let mut jobs = match agreed {
            None if warn_workers => Vec::new(),
            None => return true,
            // Arko stays, for now, with the jobs only to say so.
            Some(_) if warn_workers => self.background.jobs(),
            Some(agreed) => match self.background.close(&agreed) {
                Ok(()) => return true,
                Err(jobs) => jobs,
            },
        };
        // A moved call by what it does, as the transcript shows it.
        let names = self.job_names();
        for job in &mut jobs {
            if let Some(name) = names.get(&job.job_id) {
                job.command = name.clone();
            }
        }
        self.exit_warned = true;
        self.jobs_shown = jobs.iter().map(|job| job.job_id).collect();
        if let Some(popup) = self
            .quit_popup
            .as_ref()
            .filter(|_| !jobs.is_empty() || (self.ask_about_workers && workers > 0))
        {
            let _ = popup.send(ui::QuitAsk {
                jobs,
                workers: self
                    .crew
                    .as_ref()
                    .map(|crew| crew.running_with_parents())
                    .unwrap_or_default(),
            });
            return false;
        }
        let jobs = jobs.len();
        let them = |count: usize| if count == 1 { "it" } else { "them" };
        let text = match (workers, jobs) {
            (_, 0) => format!(
                "{} running. /exit again stops {} and quits (resuming the session lets the agent continue {}).",
                plural(workers, "worker is", "workers are"),
                them(workers),
                them(workers),
            ),
            (0, _) => format!(
                "{} running. /exit again stops {} and quits.",
                plural(jobs, "background job is", "background jobs are"),
                them(jobs),
            ),
            _ => format!(
                "{} and {} are running. /exit again stops them and quits (resuming the session lets the agent continue the {}).",
                plural(workers, "worker", "workers"),
                plural(jobs, "background job", "background jobs"),
                noun(workers, "worker", "workers"),
            ),
        };
        self.output.line(&self.output.warn(&text));
        false
    }

    /// Commands that work at any time.
    pub(crate) fn command(&self, command: &str) {
        let out = &self.output;
        match command {
            "/cost" => {
                self.publish_details();
                let report = self.details.cost();
                for line in providers::cost_lines(&report.main_parts, &report.workers, &report.plans)
                {
                    let text = line.indented();
                    match line.detail {
                        true => out.line(&out.dim(&text)),
                        false => out.line(&text),
                    }
                }
                if let Some((tokens, dollars)) = report.embeddings {
                    out.line(&format!(
                        "{} for embeddings (Voyage) while Arko ran · {} tokens",
                        crate::cache_timer::dollars(dollars),
                        remote::protocol::tokens(tokens)
                    ));
                }
            }
            "/workers" => match &self.crew {
                Some(crew) if !crew.is_empty() => {
                    for line in crew.describe(&self.handover).lines() {
                        out.line(line);
                    }
                }
                Some(_) => out.line("No workers yet. The agent starts them as it needs them."),
                None if self.settings.max_workers == 0 => {
                    out.line("Workers are off in this session (--workers 0).");
                }
                None => out.line(
                    "Old workers are archived. Start a new Arko session for native workers. /new keeps this session's old tools.",
                ),
            },
            stop if stop.split_whitespace().next() == Some("/stop-workers")
                && stop.split_whitespace().nth(1).is_some() =>
            {
                let worker = stop.split_whitespace().nth(1).unwrap_or_default();
                let stopped = match &self.crew {
                    Some(crew) => crew.stop(worker, "the user stopped the worker"),
                    None => Err("This session has no workers.".to_string()),
                };
                match stopped {
                    Ok(with) => {
                        let starter = self.crew.as_ref().and_then(|crew| crew.starter(worker));
                        out.line(&out.warn(&crew::stopping_words(
                            worker,
                            starter.as_deref(),
                            &with,
                        )));
                        // The main agent's own news of the stop doesn't say
                        // what stopped with the worker, and the agent can't
                        // list the workers of its workers.
                        if starter.is_none()
                            && !with.is_empty()
                            && let Err(error) = self.workflow().post_note(
                                Note::new(format!(
                                    "The user stopped {worker}. Its worker{} {} stopped with it.",
                                    if with.len() == 1 { "" } else { "s" },
                                    and_list(&with)
                                ))
                                .source(NoteSource::Host)
                                .to([MAIN]),
                            )
                        {
                            log::warn!("could not tell the main agent what stopped with {worker}: {error}");
                        }
                    }
                    Err(why) => out.line(&why),
                }
            }
            "/stop-workers" => {
                let stopped = self
                    .crew
                    .as_ref()
                    .map_or(0, |crew| crew.stop_all("the user stopped the workers"));
                if stopped == 0 {
                    out.line("No worker is running.");
                } else {
                    out.line(&out.warn(&format!(
                        "Stopping {}. A message from the agent resumes {}.",
                        plural(stopped, "worker", "workers"),
                        if stopped == 1 { "it" } else { "them" }
                    )));
                }
            }
            "/mcp" => self.list_mcp(),
            "/skills" => self.list_skills(),
            skills if skills.split_whitespace().next() == Some("/skills") => {
                self.skills_command(skills["/skills".len()..].trim());
            }
            "/session" => {
                self.publish_details();
                let facts = self.details.session();
                out.line(&format!("session {}", facts.id));
                out.line(&out.dim(&format!("{}", facts.dir.display())));
                out.line(&out.dim(&format!(
                    "main agent on {} · {}",
                    facts.main.shown,
                    match &facts.workers {
                        None => "no workers".to_string(),
                        Some(workers) => format!(
                            "workers on {} ({})",
                            workers.model.shown,
                            match workers.max_running {
                                None => "no limit".to_string(),
                                Some(n) => format!("up to {n} at once"),
                            }
                        ),
                    }
                )));
                out.line(&out.dim(&details::handover_text(
                    &facts.handover,
                    facts.workers.is_some(),
                )));
                if facts.workers.is_some() {
                    out.line(&out.dim(&format!(
                        "models for workers {} ({}), worker depth {}, message copies {}",
                        self.settings.worker_models.name(),
                        self.settings.worker_models.label().to_lowercase(),
                        self.settings.worker_depth,
                        crate::workers::copies_state(self.settings.message_copies)
                    )));
                    out.line(&out.dim(&format!(
                        "worker billing {}, daily API budget {}",
                        self.settings.worker_billing.name(),
                        self.settings
                            .api_budget
                            .map_or_else(|| "off".to_string(), crate::billing::money)
                    )));
                }
                out.line(&out.dim(&format!(
                    "text replies {} ({})",
                    if facts.text_replies { "on" } else { "off" },
                    agents::replies_text(facts.text_replies)
                )));
                out.line(&out.dim(&details::project_text(
                    facts.project_files,
                    facts.project_workers,
                )));
            }
            other if crate::switch::new_argument(other).is_some() => {
                out.line(&out.dim("Wait for the turn to end (or press Ctrl-C) first."))
            }
            other if conversations::resume_argument(other).is_some() => {
                out.line(&out.dim("Wait for the turn to end (or press Ctrl-C) first."))
            }
            other
                if commands::find(other)
                    .is_some_and(|command| command.runs == commands::Runs::Screen) =>
            {
                out.line(&format!(
                    "{} works in the full-screen view (arko without --repl).",
                    other.split_whitespace().next().unwrap_or(other)
                ));
            }
            // (The prompt runs it when it reads a terminal.)
            other
                if commands::find(other)
                    .is_some_and(|command| command.runs == commands::Runs::Terminal) =>
            {
                out.line(&format!(
                    "{} works at Arko's prompt in a terminal.",
                    other.split_whitespace().next().unwrap_or(other)
                ));
            }
            _ => {
                for line in commands::help_lines() {
                    out.line(&line);
                }
                out.line(&out.dim(
                    "While the agent works, what you type adds to its task, and Ctrl-C stops the turn (the workers go on). When it asks you something, type the answer.",
                ));
            }
        }
    }

    /// `/skills` gives a line for each skill, with its description and where it
    /// comes from.
    pub(crate) fn list_skills(&self) {
        self.list_skills_within(terminal_width());
    }

    /// `list_skills` with each description cut so its line fits `width`
    /// columns.
    fn list_skills_within(&self, width: usize) {
        let out = &self.output;
        self.publish_details();
        let skills = match self.details.skills() {
            Ok(skills) => skills,
            Err(error) => {
                out.line(&out.error(&format!("The skills couldn't be read ({error}).")));
                return;
            }
        };
        let home = std::env::home_dir();
        let names = skills
            .skills
            .iter()
            .map(|skill| skill.name.width())
            .max()
            .unwrap_or(0);
        // A folder leaves the description 20 columns, dropping its leading
        // folders if it has to.
        let place_room = width.saturating_sub(names + 4 + 20);
        let mut rows: Vec<(String, String, String)> = skills
            .skills
            .iter()
            .map(|skill| {
                let always = format!(
                    "{}{}",
                    if skill.always { ", always loaded" } else { "" },
                    crate::skills_command::place_notes(skill)
                );
                let place = match &skill.path {
                    Some(path) => shorten_path(
                        &with_tilde(path, home.as_deref()),
                        place_room.saturating_sub(always.width()),
                    ),
                    None => "built in".to_string(),
                };
                (
                    skill.name.clone(),
                    skill.description.clone(),
                    format!("{place}{always}"),
                )
            })
            .collect();
        rows.sort();
        if rows.is_empty() {
            out.line(&format!(
                "No skills. Arko reads them (folders with a SKILL.md) from the project's .agents/skills, .claude/skills, .skills and .arko/skills, from {}, and from ~/.agents/skills and ~/.claude/skills.",
                skills.own_folder.display()
            ));
        }
        let places = rows.iter().map(|row| row.2.width()).max().unwrap_or(0);
        let room = width.saturating_sub(names + places + 4).max(20);
        let shown: Vec<String> = rows.iter().map(|row| cut_columns(&row.1, room)).collect();
        let shown_width = shown.iter().map(|text| text.width()).max().unwrap_or(0);
        for ((name, _, place), description) in rows.iter().zip(&shown) {
            out.line(&format!(
                "{}{}  {description}{}  {}",
                out.bold(name),
                " ".repeat(names - name.width()),
                " ".repeat(shown_width - description.width()),
                out.dim(place)
            ));
        }
        if !skills.builtin_off.is_empty() {
            out.line(&out.dim(&format!(
                "Built-in skills left out ({}).",
                skills.builtin_off.join(", ")
            )));
        }
    }

    /// Whether a turn for `prompt` may end without a reply. A turn Arko
    /// starts for news may when the agent ends its turns with a reply in
    /// text, unless its message brings what the user wrote (what they typed
    /// that the last turn didn't read, or images waiting to go). With -p,
    /// none may, since standard output takes the last news turn's reply as
    /// its answer. A turn that recovers keeps what its run was saved with.
    pub(crate) fn reply_optional(&self, prompt: &Prompt) -> bool {
        prompt.is_news()
            && !self.one_shot
            && self.unread.is_empty()
            && self.pending_images.is_empty()
            && self.next_turn_ends_with_text()
    }

    /// Whether the conversation's next turn runs on a configuration whose
    /// reply in text ends its turn. A new conversation takes the session's.
    /// A saved one keeps its own (`keep_saved_configs`), unless its next
    /// message reconfigures it (`continue_options`).
    fn next_turn_ends_with_text(&self) -> bool {
        let result = match &self.conversation {
            Conversation::New => return self.main_config.tool_config.ends_task_with_text(),
            Conversation::Answered(result) => result,
            Conversation::Stopped(run) => &run.result,
        };
        let options = self.continue_options(&self.conversation);
        options
            .config
            .as_ref()
            .unwrap_or(&result.info().agent_config)
            .tool_config
            .ends_task_with_text()
    }

    /// One turn. The message goes to the main agent, and its reply is
    /// printed.
    pub(crate) async fn turn(&mut self, prompt: Prompt, input: &mut Inputs) -> TurnEnd {
        self.register_tools_when_idle().await;
        let answers_turn = matches!(prompt, Prompt::Answers);
        // A turn Arko stopped in the middle of (a crash) goes on where it
        // was saved, without a message. The message follows it, with its
        // images, which a recovery doesn't take.
        if !matches!(prompt, Prompt::Recover)
            && self.cut_back.is_none()
            && let Conversation::Stopped(run) = &self.conversation
            && matches!(run.restart, Restart::Recover)
        {
            let images = std::mem::take(&mut self.pending_images);
            let recovered = Box::pin(self.turn(Prompt::Recover, input)).await;
            self.pending_images = images;
            if let TurnEnd::Exit = recovered {
                return TurnEnd::Exit;
            }
            // A turn that still couldn't go on takes no message either, so
            // the message waits for the next one.
            if let Conversation::Stopped(run) = &self.conversation
                && matches!(run.restart, Restart::Recover)
            {
                if let Prompt::User(text) = &prompt {
                    let read = self.labelled.take().unwrap_or_else(|| text.clone());
                    let images = std::mem::take(&mut self.pending_images);
                    self.keep_unread(vec![(read, images)], true);
                    self.say(
                        Level::Info,
                        "  (the turn still can't go on, so this message waits for your next one)",
                    );
                }
                return recovered;
            }
        }
        self.exit_warned = false;
        self.jobs_shown.clear();
        self.news_hint_shown = false;
        self.alert_hint_shown = false;
        // A session takes its first message's start as its name, as -p does.
        if let Prompt::User(text) = &prompt
            && self.settings.title.is_none()
            && !text.trim().is_empty()
        {
            self.settings.title = Some(ui::cut(text.trim(), 80));
            if let Err(error) = self.session.save_settings(&self.settings) {
                log::warn!("could not save the session's title: {error}");
            }
            self.publish_title();
            self.name_by_model(text);
        }
        // The user's message that starts it, which can be edited once the
        // turn says where it is in the conversation.
        let user_item = match &prompt {
            Prompt::User(text) => self
                .feed
                .last_turn_message()
                .filter(|item| item.text == text.trim())
                .map(|item| item.id),
            _ => None,
        };
        self.feed.turn_started();
        // The main agent's model is the conversation's from now on.
        self.publish_models();
        let workflow = self.workflow().clone();
        // A message after a stop goes to the stopped task, which resumes.
        let resumes = !matches!(prompt, Prompt::Recover)
            && matches!(&self.conversation, Conversation::Stopped(run) if run.restart != Restart::Recover);
        let opening = prompt.opening();
        let about = self.subjects(&prompt);
        if matches!(prompt, Prompt::User(_)) {
            self.user_present();
        }
        let words = match &prompt {
            Prompt::User(text) => Some(text.clone()),
            _ => None,
        };
        // A branch made before its conversation's first message has none, so
        // it starts from this message, as one cut back to its first does,
        // and goes on from the report its conversation began from.
        if self.cut_back.is_none()
            && let Conversation::Answered(result) = &self.conversation
            && let Ok(task) = result.task()
            && task.conversation.messages.is_empty()
        {
            self.cut_report = task
                .handovers
                .last()
                .map(|handover| handover.report.clone());
            self.cut_back = Some(0);
        }
        let (mut message, reply_optional) = self.compose(prompt);
        let told_stopped_jobs = message.contains(STOPPED_JOBS);
        let cut = self.cut_back.take();
        // A conversation cut back to its first message is named by the new
        // one.
        let retitle = words.filter(|_| cut == Some(0));
        // A conversation that began from a handover's report, cut back to
        // its first message. The new one goes on from the report too.
        if let Some(report) = self.cut_report.take()
            && cut == Some(0)
        {
            message = arko_agents::HandoverSeed {
                task_prompt: message,
                context: None,
                ids: Vec::new(),
            }
            .message(&report);
        }
        if let Some(opening) = opening
            && let Some(notice) = opening.notice(&about)
        {
            self.say_opening(&format!("  {notice}"), opening.beside_rows(&about));
        }
        if resumes {
            self.say(Level::Info, "  ✎ added. The agent resumes where it stopped");
        }
        let spent_before = self.spent();
        let started = Instant::now();
        // While the agent works its monitors' news reaches it as notes, so
        // their warnings needn't come before its cache expires.
        if let (Some(run), Some(jobs)) = (self.conversation_run(), self.background.manager()) {
            jobs.set_prompt_cache_expiry(run, None);
        }
        // (The session keeps where the conversation stands while the turn's
        // task has its own.)
        let conversation = self.conversation.clone();
        // Where this turn's message goes in the conversation.
        let at = cut.unwrap_or(match &conversation {
            Conversation::New => 0,
            Conversation::Answered(result) => result
                .task()
                .map_or(0, |task| task.conversation.messages.len()),
            Conversation::Stopped(run) => run
                .result
                .task()
                .map_or(0, |task| task.conversation.messages.len()),
        });
        let mut options = self
            .continue_options(&conversation)
            .reply_optional(reply_optional);
        if let Some(index) = cut {
            options = options.cut_back_to(index);
        }
        // The configuration a new conversation starts on, when it isn't the
        // one the workflow was built with.
        let new_config = match &conversation {
            Conversation::New => self.new_conversation_config(),
            _ => None,
        };
        // The images the user's message sends.
        let images = std::mem::take(&mut self.pending_images);
        if !images.is_empty() {
            options = options.images(images.clone());
        }
        let call = {
            let workflow = workflow.clone();
            tokio::spawn(async move {
                match conversation {
                    Conversation::New => {
                        let mut options = RunOptions::new()
                            .images(images)
                            .reply_optional(reply_optional);
                        if let Some(config) = new_config {
                            options = options.config(config);
                        }
                        workflow.run_agent_with(MAIN, &message, options).await
                    }
                    Conversation::Answered(previous) => {
                        workflow
                            .continue_agent_with(&previous, &message, options)
                            .await
                    }
                    // A stopped run is cut back whatever its state.
                    Conversation::Stopped(run) if cut.is_some() => {
                        workflow
                            .continue_agent_with(&run.result, &message, options)
                            .await
                    }
                    Conversation::Stopped(run) => {
                        workflow.restart_with(&run, &message, options).await
                    }
                }
            })
        };
        tokio::pin!(call);
        let mut notes: Vec<(u64, (String, Vec<arko_ai::Image>))> = Vec::new();
        // Lines typed without a terminal, each its own turn later, with the
        // message as the agent reads it.
        let mut queued: Vec<(String, String)> = Vec::new();
        let mut stop = TurnStop::NotAsked;
        // (Its ticks run only while a stop waits for the run it stops.)
        let mut stop_again = tokio::time::interval(STOP_AGAIN);
        stop_again.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut exit = false;
        let outcome = loop {
            tokio::select! {
                outcome = &mut call => break outcome,
                _ = stop_again.tick(), if stop == TurnStop::Wanted => {
                    if self.stop_main(&workflow) {
                        stop = TurnStop::Stopping;
                    }
                    continue;
                }
                (event, mut reply) = input.next_event(false) => {
                    // A stop, a quit and the like are accepted as they are
                    // read.
                    if !event.is_send() {
                        reply.accept(Delivery::Command, None);
                    }
                    let sent = match event {
                        Event::Request(request) => {
                            Box::pin(self.request(request, input.waiting())).await;
                            continue;
                        }
                        Event::Question(question) => {
                            if question
                                .answer
                                .as_ref()
                                .is_some_and(|answer| answer.is_closed() && !answer.is_woken())
                            {
                                continue;
                            }
                            self.flush_printer().await;
                            if question
                                .answer
                                .as_ref()
                                .is_some_and(|answer| answer.is_closed() && !answer.is_woken())
                            {
                                continue;
                            }
                            let run = question.run;
                            self.question_asked(question);
                            // What the user sent that the agent hasn't read,
                            // typed or an answer kept for it, reaches it at
                            // once, though it waits now (in Claude Code it
                            // waits once the turn ended).
                            if !unread_notes(&notes, &workflow).is_empty() || self.notes_waiting(run) {
                                self.wake_waits();
                            }
                            continue;
                        }
                        Event::Woken | Event::Finished(_) | Event::Alert(_) => continue,
                        Event::Input(Some(Input::Background(agent))) => {
                            self.move_to_background(&agent);
                            continue;
                        }
                        // Their note reaches the agent at its next step.
                        Event::Input(Some(Input::AnswerQuestions(answers)))
                        | Event::Remote(Action::AnswerQuestions(answers)) => {
                            self.answer_questions(answers, &mut reply);
                            continue;
                        }
                        Event::Input(Some(Input::DismissQuestions(ids)))
                        | Event::Remote(Action::DismissQuestions(ids)) => {
                            self.dismiss_questions(ids, &mut reply);
                            continue;
                        }
                        Event::Input(Some(Input::AnswerApprovals(answers))) => {
                            self.answer_approvals(answers, Some(self.input_source), &mut reply);
                            continue;
                        }
                        Event::Remote(Action::AnswerApprovals(answers)) => {
                            self.answer_approvals(answers, Some(Source::Web), &mut reply);
                            continue;
                        }
                        Event::Remote(
                            action @ (Action::Background { .. } | Action::StopJob { .. }),
                        ) => {
                            self.page_job_action(action);
                            continue;
                        }
                        Event::Input(Some(Input::Interrupt)) | Event::Remote(Action::Stop) => {
                            if stop == TurnStop::Stopping {
                                self.output.line(&self.output.dim("  (the agents are stopping, in up to 10 s)"));
                            } else {
                                stop = self.stop(&workflow, stop);
                            }
                            continue;
                        }
                        Event::Input(Some(Input::Eof) | None) => {
                            exit = true;
                            stop = self.stop(&workflow, stop);
                            continue;
                        }
                        Event::Input(Some(Input::Quit(agreed))) => {
                            if self.mirrored(|harness| harness.may_exit(agreed)) {
                                exit = true;
                                stop = self.stop(&workflow, stop);
                            }
                            continue;
                        }
                        event => match self.read_sent(event, reply, input, Phase::Turn).await {
                            Read::Sent(sent) => sent,
                            Read::Done | Read::Other => continue,
                        },
                    };
                    let (text, read, files_words, files, source, attached, mut reply) = match self.admit(sent, Phase::Turn) {
                        None => continue,
                        Some(Admitted::Command {
                            command,
                            source,
                            confirmed,
                            reply,
                        }) => {
                            if self
                                .run_command(&command, source, Phase::Turn, input, reply, confirmed)
                                .await
                            {
                                exit = true;
                                stop = self.stop(&workflow, stop);
                            }
                            continue;
                        }
                        Some(Admitted::Message {
                            text,
                            read,
                            files_words,
                            files,
                            source,
                            attached,
                            reply,
                        }) => (text, read, files_words, files, source, attached, reply),
                    };
                    // The images an app's message sends go with its note.
                    let images = std::mem::take(&mut self.pending_images);
                    let shown = std::mem::take(&mut self.pending_refs);
                    // A message that answers questions the agent waits for
                    // is the answer. Any other goes as a note, which a
                    // wait for an answer ends for.
                    match self.reply_text(&read, &attached) {
                        Replied::Answered { not_posted } => {
                            self.output.echo(&self.output.dim("  ✎ answered"));
                            let item = self.feed.user_with_files(&text, source, Delivery::Answer, Vec::new(), files);
                            let partial =
                                self.partly(&reply, Vec::new(), joined(not_posted, files_words));
                            reply.accept_partly(Delivery::Answer, Some(item), partial);
                        }
                        // One that answers questions went as their note, which
                        // the agent reads at its next step (its images with
                        // it, in a note of their own). A wait for others ends
                        // for it.
                        Replied::Noted { not_posted, .. } => {
                            self.output.echo(&self.output.dim(
                                "  ✎ added to the task, and the agent reads it at its next step",
                            ));
                            let item = self.feed.user_with_files(&text, source, Delivery::Note, Vec::new(), files);
                            let posted = not_posted.is_none();
                            let mut not_passed = joined(not_posted, files_words);
                            if !images.is_empty()
                                && let Some(run) = self.feed.questions_conversation()
                                && let Err(error) = self.post_users_note(
                                    &workflow,
                                    None,
                                    Note::new("").to([MAIN]).for_run(run).images(images),
                                )
                            {
                                match reply.tracked() {
                                    true => {
                                        let images = format!("The images didn't go with it ({error}).");
                                        not_passed = Some(match not_passed {
                                            Some(why) => format!("{why} {images}"),
                                            None => images,
                                        });
                                    }
                                    false => self.say(
                                        Level::Error,
                                        &format!("  could not pass the images on ({error})"),
                                    ),
                                }
                            }
                            let partial = self.partly(&reply, Vec::new(), not_passed);
                            reply.accept_partly(Delivery::Note, Some(item), partial);
                            if posted {
                                self.wake_waits();
                            }
                        }
                        Replied::Plain { text: labelled, .. } if self.queue_lines => {
                            let item = self.feed.user_with_files(&text, source, Delivery::Queued, Vec::new(), files);
                            queued.push((text, labelled));
                            let partial = self.partly(&reply, Vec::new(), files_words);
                            reply.accept_partly(Delivery::Queued, Some(item), partial);
                        }
                        Replied::Plain { text: labelled, settled } => {
                            // (One the agent doesn't get to read goes with
                            // the next message as it reads it, its images
                            // too.)
                            let unread = (read, images.clone());
                            let note = Note::new(labelled).to([MAIN]).once().images(images);
                            match self.post_users_note(&workflow, None, note) {
                                Ok(seq) => {
                                    self.output.echo(&self.output.dim(
                                        "  ✎ added to the task, and the agent reads it at its next step",
                                    ));
                                    let item = self.feed.note_with_files(&text, source, seq.seq, shown, files);
                                    notes.push((seq.seq, unread));
                                    let partial = self.partly(&reply, Vec::new(), files_words);
                                    reply.accept_partly(Delivery::Note, Some(item), partial);
                                    self.wake_waits();
                                }
                                // Refused only when nothing of it happened. One
                                // that answered Arko's own question did that.
                                Err(error) if settled && reply.tracked() => {
                                    let partial = Partial {
                                        dropped: Vec::new(),
                                        words: Some(format!("Couldn’t pass that on ({error}).")),
                                    };
                                    reply.accept_partly(Delivery::Answer, None, Some(partial));
                                }
                                Err(error) => {
                                    let words = format!("Couldn’t pass that on ({error}).");
                                    if !reply.refuse(RefusalKind::Undelivered, words) {
                                        self.say(
                                            Level::Error,
                                            &format!("  could not pass that on ({error})"),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
        };
        self.flush_printer().await;
        // The jobs that finished meanwhile told the agent as it worked,
        // unless an update came during its last request (below).
        let finished = input.drain_finished();
        let outcome = outcome.unwrap_or_else(|error| {
            Err(WorkflowError::Channel(format!(
                "the turn's task failed ({error})"
            )))
        });
        self.end_lost_wait();
        let end = match outcome {
            Ok(result) => {
                let unread = unread_notes(&notes, &workflow);
                // A turn Arko started for news may end without a reply.
                let reply = result.summary.trim();
                if !reply.is_empty() {
                    self.output.echo("");
                    // With -p, a reply the workers' news or a turn for what
                    // the user typed will follow isn't the answer.
                    if self.one_shot && (self.news_coming() || !unread.is_empty()) {
                        self.output.line(reply);
                    } else {
                        self.output.answer(reply);
                    }
                    self.feed.reply(reply);
                }
                self.keep_unread(unread, true);
                // Its task keeps that update for the next turn, which the
                // job starts as if it finished now.
                let jobs = self.background.manager();
                if let Ok(task) = result.task() {
                    input.late = finished
                        .into_iter()
                        .find(|job| waits_with(task, job, jobs.as_deref()));
                    // So does a monitor's news.
                    input.late_alert = alert_waits(
                        task,
                        result.agent_run_id,
                        jobs.as_deref(),
                        self.warnings_wake(),
                    );
                }
                self.show_questions_of(Some(result.agent_run_id));
                self.conversation = Conversation::Answered(result);
                self.track_conversations();
                self.retitle(retitle);
                TurnEnd::Answered
            }
            Err(WorkflowError::AgentStopped { .. } | WorkflowError::Cancelled)
                if stop == TurnStop::Stopping =>
            {
                self.output.echo(&self.output.warn(STOPPED));
                self.feed.turn_stopped(STOPPED);
                self.keep_unread(unread_notes(&notes, &workflow), false);
                self.track_conversations();
                self.conversation = conversation_of(&workflow, self.conversations.current_run());
                TurnEnd::Stopped
            }
            Err(error) => {
                // In the row of the error that ended it, where that shows,
                // which the line output printed as it came.
                let paused = matches!(
                    &error,
                    WorkflowError::AgentPaused {
                        pause: arko_workflows::policy::AgentPause::ErrorRecovery { .. },
                        ..
                    }
                );
                let (said, in_its_row) = self.feed.turn_ended_at_error(&error.to_string(), paused);
                if !in_its_row {
                    self.echo_line(Level::Error, &said);
                }
                self.keep_unread(unread_notes(&notes, &workflow), false);
                self.recover_after_error(&workflow);
                self.tell_stopped_jobs_again(told_stopped_jobs);
                TurnEnd::Failed
            }
        };
        self.settle_tools();
        self.publish_cache_route();
        // (Before the footer ends the turn in the feed, so a client that
        // sees it ended can edit the message.)
        if let Some(item) = user_item {
            self.mark_message(item, at);
        }
        // The answers the agent was given leave, and the others stay for
        // its next turn.
        self.settle_answer_notes();
        self.footer(spent_before, started);
        // (Which calls stood this turn, for when the conversation is
        // restored. It writes to the disk.)
        let feed = self.feed.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || feed.save_stood_calls()).await {
            log::warn!("could not keep the calls that stood ({error})");
        }
        self.tell_monitors_of_the_cache();
        // (Its latest request, for when the session opens again.)
        self.save_keep_warm();
        if exit {
            return TurnEnd::Exit;
        }
        // Lines read without a terminal, each its own turn, as the agent
        // reads them.
        for (line, labelled) in queued {
            self.labelled = Some(labelled);
            if let TurnEnd::Exit = Box::pin(self.turn(Prompt::User(line), input)).await {
                return TurnEnd::Exit;
            }
        }
        // What the user typed that the agent replied before reading starts
        // a turn of its own, as the workers' news does. (After a stop or a
        // failure it waits for the next message.)
        if matches!(end, TurnEnd::Answered) && !self.unread.is_empty() {
            return Box::pin(self.turn(Prompt::Unread, input)).await;
        }
        // So do the user's answers the agent wasn't given before its turn
        // ended (a turn for them gives them at its start).
        if matches!(end, TurnEnd::Answered)
            && !answers_turn
            && self
                .conversation_run()
                .is_some_and(|run| self.notes_waiting(run))
        {
            return Box::pin(self.turn(Prompt::Answers, input)).await;
        }
        end
    }

    /// Whether the workers have news for the main agent, or will have.
    pub(crate) fn news_coming(&self) -> bool {
        self.crew
            .as_ref()
            .is_some_and(|crew| !crew.running().is_empty() || crew.has_mail())
    }

    /// While the main agent's conversation waits for a message, the
    /// workers' news (their reports and messages) starts a turn of it.
    pub(crate) async fn deliver_news(&mut self, input: &mut Inputs) -> News {
        input.drain_woken();
        loop {
            let Some(crew) = self.crew.clone() else {
                return News::Done;
            };
            if !crew.has_mail() {
                return News::Done;
            }
            if !self.conversation.replied() {
                if !self.news_hint_shown && !self.one_shot {
                    self.news_hint_shown = true;
                    self.say(
                        Level::Info,
                        "  (the workers' news goes with your next message)",
                    );
                }
                return News::Waiting;
            }
            let resent = crew.has_resent_mail();
            match self.turn(Prompt::News { resent }, input).await {
                TurnEnd::Answered => input.drain_woken(),
                TurnEnd::Exit => return News::Exit,
                TurnEnd::Stopped => return News::Stopped,
                TurnEnd::Failed => return News::Failed,
            }
        }
    }

    /// While the main agent's conversation waits for a message, a background
    /// job of its that finished starts a turn of it. The job's terminal
    /// update reaches the agent as the turn starts. (One that finishes while
    /// the agent works reaches it as a note.)
    pub(crate) async fn deliver_finished(
        &mut self,
        finished: arko_agents::terminal::JobFinished,
        input: &mut Inputs,
    ) -> News {
        let run = match &self.conversation {
            Conversation::New => return News::Done,
            Conversation::Answered(result) => result.agent_run_id,
            Conversation::Stopped(run) => run.result.agent_run_id,
        };
        if finished.owner != run {
            return News::Done;
        }
        if !self.conversation.replied() {
            self.say(
                Level::Info,
                "  (a job finished. Its update goes with your next message)",
            );
            return News::Waiting;
        }
        // Others that finished meanwhile go with it, and the monitors' news
        // the task holds.
        let jobs: Vec<uuid::Uuid> = std::iter::once(finished)
            .chain(input.drain_finished())
            .filter(|job| job.owner == run)
            .map(|job| job.job_id)
            .collect();
        input.late_alert = None;
        match self.turn(Prompt::Jobs(jobs), input).await {
            TurnEnd::Answered => News::Done,
            TurnEnd::Exit => News::Exit,
            TurnEnd::Stopped => News::Stopped,
            TurnEnd::Failed => News::Failed,
        }
    }

    /// While the main agent's conversation waits for a message, a monitor of
    /// its that alerted, or is about to end, starts a turn of it. The
    /// monitor's news reaches the agent as the turn starts. (News that comes
    /// while the agent works reaches it as a note.) An alert whose news a
    /// turn that started meanwhile took starts none, even if news that
    /// wakes no one (a job the user stopped) waits.
    pub(crate) async fn deliver_alert(&mut self, alert: Alert, input: &mut Inputs) -> News {
        let run = match &self.conversation {
            Conversation::New => return News::Done,
            Conversation::Answered(result) => result.agent_run_id,
            Conversation::Stopped(run) => run.result.agent_run_id,
        };
        if alert.owner != run {
            return News::Done;
        }
        if !alert.late
            && !self
                .background
                .manager()
                .is_some_and(|jobs| jobs.has_alerts(run))
        {
            return News::Done;
        }
        if !self.conversation.replied() {
            // A monitor alerts again each minute while its news comes. The
            // user is told once until their next message.
            if alert.ends_soon {
                self.say(
                    Level::Info,
                    "  (a monitor is about to end. Its notice goes with your next message)",
                );
            } else if !self.alert_hint_shown {
                self.alert_hint_shown = true;
                self.say(
                    Level::Info,
                    "  (a monitor's alert goes with your next message)",
                );
            }
            return News::Waiting;
        }
        // Other alerts go with it, and the job updates the task holds.
        let drained = input.drain_alerts();
        input.late = None;
        // The monitors it is for, meaning those whose news came meanwhile too, of
        // its kind (a warning, or an alert).
        let mut monitors: Vec<uuid::Uuid> = alert.job.into_iter().collect();
        for other in drained {
            let warning = matches!(other.kind, arko_agents::terminal::AlertKind::EndsSoon);
            if other.owner == run && warning == alert.ends_soon && !monitors.contains(&other.job_id)
            {
                monitors.push(other.job_id);
            }
        }
        // A warning says how long its monitor has left.
        let opening = if alert.ends_soon {
            Opening::EndsSoon(alert.job.and_then(|job| self.monitor_minutes_left(job)))
        } else {
            Opening::Alert
        };
        match self.turn(Prompt::Monitor(opening, monitors), input).await {
            TurnEnd::Answered => News::Done,
            TurnEnd::Exit => News::Exit,
            TurnEnd::Stopped => News::Stopped,
            TurnEnd::Failed => News::Failed,
        }
    }

    /// Who and what the turn `prompt` starts for news is about, which its
    /// line in the transcript names.
    fn subjects(&self, prompt: &Prompt) -> Subjects {
        match prompt {
            Prompt::News { .. } => {
                let (Some(workflow), Some(run)) = (
                    self.crew.as_ref().and_then(|crew| crew.workflow()),
                    self.conversation_run(),
                ) else {
                    return Subjects::default();
                };
                let runs = workflow.subagents();
                Subjects::of_mail(
                    &workflow.pending_news(run),
                    |from| {
                        runs.iter()
                            .find(|worker| worker.run_id == from)
                            .map(|worker| worker.handle.clone())
                    },
                    |who, heard, body| {
                        let report = (heard == crate::openings::Heard::Report).then_some(body);
                        self.feed.shows_worker_row(who, report)
                    },
                )
            }
            // What each ran is in the conversation, in the call that
            // started it, as a reopened session reads it.
            Prompt::Jobs(jobs) | Prompt::Monitor(_, jobs) => {
                let task = match &self.conversation {
                    Conversation::Answered(result) => result.task().ok(),
                    _ => None,
                };
                let messages = task
                    .as_ref()
                    .map_or(&[][..], |task| task.conversation.messages.as_slice());
                Subjects {
                    commands: jobs
                        .iter()
                        .map(|job| remote::job_ran(messages, *job))
                        .collect(),
                    ..Subjects::default()
                }
            }
            _ => Subjects::default(),
        }
    }

    /// How many minutes monitor `job` has left (0 for less than one), while
    /// it runs and has an expiry timer.
    fn monitor_minutes_left(&self, job: uuid::Uuid) -> Option<u64> {
        let info = self
            .background
            .manager()?
            .jobs()
            .into_iter()
            .find_map(|info| match info.kind {
                arko_agents::terminal::JobKind::Monitor(monitor) if info.job_id == job => {
                    Some(monitor)
                }
                _ => None,
            })?;
        crate::jobs::monitor_expires(info.lifetime).then(|| minutes_left(info.expires_at))
    }

    /// The main agent's run, once its conversation started.
    pub(crate) fn conversation_run(&self) -> Option<uuid::Uuid> {
        match &self.conversation {
            Conversation::New => None,
            Conversation::Answered(result) => Some(result.agent_run_id),
            Conversation::Stopped(run) => Some(run.result.agent_run_id),
        }
    }

    /// Tells the main agent's monitors when its prompt cache expires (see
    /// [`cache_expiry`]), so a warning before a monitor ends that would come
    /// after that wakes the idle agent before it instead.
    pub(crate) fn tell_monitors_of_the_cache(&self) {
        self.tell_monitors_of_the_window();
        if let (Some(run), Some(jobs)) = (self.conversation_run(), self.background.manager()) {
            let expiry = cache_expiry(&lock(&self.stats));
            jobs.set_prompt_cache_expiry(run, expiry);
        }
    }

    /// How long a monitor's warning wakes the agent for now, which is the session's
    /// setting, which `auto` takes from the main agent's prompt cache.
    pub(crate) fn monitor_window(&self) -> Option<Duration> {
        let cache = lock(&self.stats).cache_lifetime;
        self.settings.monitor_wakes.within(cache)
    }

    /// Tells the monitors how long their warnings wake the agent for (see
    /// [`monitor_window`](Self::monitor_window)). It changes with the
    /// setting, and with the cache when the main agent's model changes or a
    /// Claude Code cache write shows its lifetime.
    pub(crate) fn tell_monitors_of_the_window(&self) {
        if let Some(jobs) = self.background.manager() {
            jobs.set_warning_wakes_within(self.monitor_window());
        }
        self.gauges.touch();
    }

    /// The user wrote just now, so the monitors' warnings go on waking the
    /// agent for a while.
    pub(crate) fn user_present(&mut self) {
        self.user_active_at = std::time::SystemTime::now();
        if let Some(jobs) = self.background.manager() {
            jobs.set_user_active_at(self.user_active_at);
        }
    }

    /// Whether a monitor's warning wakes the agent now, meaning the user wrote within
    /// the time warnings wake it for.
    pub(crate) fn warnings_wake(&self) -> bool {
        let within = self.monitor_window();
        let since = self.user_active_at.elapsed().unwrap_or_default();
        within.is_none_or(|within| since < within)
    }

    /// Ctrl+B moves the calls `agent` runs (the main agent, or a worker by
    /// its ID) to the background at once, a shell command or another long
    /// call (an MCP tool, `index_create`).
    pub(crate) fn move_to_background(&self, agent: &str) {
        let workers = self.workflow().subagents();
        // The runs that aren't workers' are the main agent's.
        let runs: Vec<uuid::Uuid> = self
            .background
            .movable()
            .into_iter()
            .filter(
                |run| match workers.iter().find(|worker| worker.run_id == *run) {
                    Some(worker) => worker.handle == agent,
                    None => agent == remote::MAIN_AGENT,
                },
            )
            .collect();
        let moved: usize = runs
            .into_iter()
            .map(|run| self.background.move_run(run))
            .sum();
        if moved == 0 {
            self.say(Level::Info, &format!("  {NOTHING_TO_MOVE}"));
        }
    }

    /// Moves the running call `item` (a feed item) to the background, or
    /// with `None` the main agent's calls that can move.
    pub(crate) fn move_call(&self, item: Option<u64>) -> Result<(), String> {
        let Some(jobs) = self.background.manager() else {
            return Err(NOTHING_TO_MOVE.into());
        };
        let moved = match item {
            None => {
                let main: Vec<uuid::Uuid> = {
                    let workers = self.workflow().subagents();
                    self.background
                        .movable()
                        .into_iter()
                        .filter(|run| !workers.iter().any(|worker| worker.run_id == *run))
                        .collect()
                };
                return match main
                    .into_iter()
                    .map(|run| jobs.move_to_background(run, None))
                    .sum()
                {
                    0 => Err(NOTHING_TO_MOVE.into()),
                    _ => Ok(()),
                };
            }
            Some(item) => crate::jobs::movable_call(&self.feed, &jobs, item)
                .is_some_and(|(owner, call)| jobs.move_to_background(owner, Some(call)) > 0),
        };
        if moved {
            Ok(())
        } else {
            Err("That call can't move to the background now.".into())
        }
    }

    /// Stops the background job `job` for the user, and returns its name
    /// as `/jobs` shows it.
    pub(crate) fn stop_job(&self, job: uuid::Uuid) -> Result<String, String> {
        let not_running = || "That job isn't running.".to_string();
        let jobs = self.background.manager().ok_or_else(not_running)?;
        let found = jobs
            .jobs()
            .into_iter()
            .find(|running| running.job_id == job)
            .ok_or_else(not_running)?;
        jobs.stop_for_user(found.owner, job)
            .map_err(|_| not_running())?;
        Ok(self.job_name(&found))
    }

    /// The restored rows of `owner`'s calls that moved to the background
    /// say how their jobs ended, with an earlier Arko or since. Those still
    /// running say so until they end.
    pub(crate) fn end_restored_jobs(&self, owner: uuid::Uuid) {
        let Some(jobs) = self.background.manager() else {
            return;
        };
        for job in self.feed.moved_jobs() {
            if let Ok(snapshot) = jobs.status(owner, job, None)
                && snapshot.state.is_terminal()
            {
                self.feed
                    .job_ended_earlier(job, crate::jobs::ending(&snapshot).0);
            }
        }
    }

    /// A job as `/jobs` names it (see [`crate::jobs::job_name`]).
    fn job_name(&self, job: &arko_agents::terminal::JobInfo) -> String {
        crate::jobs::job_name(&self.feed, job)
    }

    /// The names of the background jobs running, for the quit popup (see
    /// [`crate::jobs::popup_names`]), by job.
    fn job_names(&self) -> std::collections::HashMap<uuid::Uuid, String> {
        self.background
            .manager()
            .map(|jobs| crate::jobs::popup_names(&self.feed, &jobs))
            .unwrap_or_default()
    }

    /// The web page's Move to background or Stop is done, and what didn't
    /// work is said.
    pub(crate) fn page_job_action(&mut self, action: Action) {
        match action {
            Action::Background { item } => {
                if let Err(why) = self.move_call(item) {
                    self.feed.notice(Level::Info, &why);
                }
            }
            Action::StopJob { job } => match self.stop_job(job) {
                Ok(name) => self.say(
                    Level::Info,
                    &format!("Stopped job {} ({name}).", &job.to_string()[..8]),
                ),
                Err(why) => self.feed.notice(Level::Info, &why),
            },
            _ => {}
        }
    }

    /// `/jobs` lists the background jobs running, and `/jobs stop N` or
    /// `/jobs stop all` stops them. N is the number the last `/jobs`
    /// showed.
    pub(crate) fn jobs_command(&mut self, argument: &str) {
        let running = self
            .background
            .manager()
            .map(|jobs| jobs.jobs())
            .unwrap_or_default();
        let words: Vec<&str> = argument.split_whitespace().collect();
        let text = match words.as_slice() {
            [] if running.is_empty() => {
                self.jobs_listed.clear();
                "No background jobs are running.".to_string()
            }
            [] => {
                self.jobs_listed = running
                    .iter()
                    .map(|job| (job.job_id, self.job_name(job)))
                    .collect();
                let agents: Vec<String> = running
                    .iter()
                    .map(|job| self.gauges.agent_of(job.owner))
                    .collect();
                let width = agents.iter().map(String::len).max().unwrap_or(0);
                let mut lines: Vec<String> = running
                    .iter()
                    .zip(&agents)
                    .zip(&self.jobs_listed)
                    .enumerate()
                    .map(|(index, ((job, agent), (_, name)))| {
                        let (kind, about) = match &job.kind {
                            arko_agents::terminal::JobKind::Call { .. } => {
                                ("call", remote::duration_words(job.started.elapsed()))
                            }
                            arko_agents::terminal::JobKind::Monitor(info) => {
                                ("monitor", monitor_about(info))
                            }
                            _ => ("command", remote::duration_words(job.started.elapsed())),
                        };
                        format!(
                            "{:<3}{agent:<width$}  {kind:<8} {name} · {about}",
                            index + 1
                        )
                    })
                    .collect();
                lines.push(if running.len() == 1 {
                    "/jobs stop 1 stops it.".to_string()
                } else {
                    "/jobs stop 2 stops the second, and /jobs stop all stops them all.".to_string()
                });
                lines.join("\n")
            }
            ["stop", "all"] if running.is_empty() => "No background jobs are running.".to_string(),
            ["stop", "all"] => {
                let stopped = running
                    .iter()
                    .filter(|job| self.stop_job(job.job_id).is_ok())
                    .count();
                match stopped {
                    1 => "Stopped 1 background job.".to_string(),
                    stopped => format!("Stopped {stopped} background jobs."),
                }
            }
            ["stop", number] => {
                // As the last /jobs numbered them, or as it would now.
                let listed = if self.jobs_listed.is_empty() {
                    running
                        .iter()
                        .map(|job| (job.job_id, self.job_name(job)))
                        .collect()
                } else {
                    self.jobs_listed.clone()
                };
                match number
                    .parse::<usize>()
                    .ok()
                    .and_then(|number| listed.get(number.checked_sub(1)?))
                {
                    Some((job, name)) => match self.stop_job(*job) {
                        Ok(_) => format!("Stopped job {number} ({name})."),
                        Err(_) => format!("Job {number} ({name}) already ended."),
                    },
                    None => format!("There's no job {number}. /jobs lists them."),
                }
            }
            _ => "/jobs lists the background jobs, and /jobs stop N or /jobs stop all stops them."
                .to_string(),
        };
        self.mirrored(|harness| {
            for line in text.lines() {
                harness.output.line(line);
            }
        });
    }

    /// Without a terminal (with -p, or input from a pipe), Arko waits for
    /// the workers before it ends. Their news goes to the agent as it
    /// comes. Returns how the last turn ended.
    pub(crate) async fn finish_workers(&mut self, input: &mut Inputs) -> TurnEnd {
        let mut said = false;
        loop {
            let news = self.deliver_news(input).await;
            let Some(crew) = self.crew.clone() else {
                return TurnEnd::Answered;
            };
            // (A worker's report is in the mailbox as it stops running.)
            let running = crew.running();
            match news {
                News::Exit => return TurnEnd::Exit,
                News::Stopped => {
                    crew.stop_all("the user stopped Arko");
                    return TurnEnd::Stopped;
                }
                // News that came as the last turn ended.
                News::Done if crew.has_mail() => continue,
                News::Done if running.is_empty() => return TurnEnd::Answered,
                // The conversation can't take the news (a turn failed).
                News::Waiting | News::Failed if running.is_empty() => return TurnEnd::Failed,
                _ => {}
            }
            if !said {
                said = true;
                self.output.line(&self.output.dim(&format!(
                    "Waiting for {} (Ctrl-C stops {})…",
                    and_list(&running),
                    if running.len() == 1 { "it" } else { "them" }
                )));
            }
            let (event, mut reply) = input.next_event(true).await;
            // A stop, a quit and the like are accepted as they are read.
            if !event.is_send() {
                reply.accept(Delivery::Command, None);
            }
            match event {
                Event::Woken => {}
                Event::Finished(finished) => {
                    if let News::Exit = self.deliver_finished(finished, input).await {
                        return TurnEnd::Exit;
                    }
                }
                Event::Alert(alert) => {
                    if let News::Exit = self.deliver_alert(alert, input).await {
                        return TurnEnd::Exit;
                    }
                }
                Event::Question(question) => drop(question),
                Event::Request(request) => {
                    self.only_workers = true;
                    Box::pin(self.request(request, input.waiting())).await;
                    self.only_workers = false;
                }
                // (A line typed at the prompt goes nowhere now. A client's is
                // refused.)
                Event::Input(Some(Input::Line(_))) => {
                    reply.refuse(
                        RefusalKind::Closed,
                        "Arko is only waiting for the workers now, so messages aren't taken.",
                    );
                }
                Event::Input(Some(Input::Background(agent))) => self.move_to_background(&agent),
                Event::Remote(action @ (Action::Background { .. } | Action::StopJob { .. })) => {
                    self.page_job_action(action)
                }
                Event::Remote(
                    Action::Message { .. }
                    | Action::Continue(_)
                    | Action::Answer { .. }
                    | Action::Reply { .. }
                    | Action::AnswerQuestions(_)
                    | Action::DismissQuestions(_)
                    | Action::AnswerApprovals(_)
                    | Action::Send { .. },
                )
                | Event::Input(Some(
                    Input::Message(_)
                    | Input::Answer { .. }
                    | Input::AnswerQuestions(_)
                    | Input::DismissQuestions(_)
                    | Input::AnswerApprovals(_),
                )) => {
                    const WORDS: &str =
                        "Arko is only waiting for the workers now, so messages aren't taken.";
                    if !reply.refuse(RefusalKind::Closed, WORDS) {
                        self.feed.notice(Level::Warn, WORDS);
                    }
                }
                Event::Input(Some(Input::Interrupt | Input::Eof | Input::Quit(_)) | None)
                | Event::Remote(Action::Stop) => {
                    let stopped = crew.stop_all("the user stopped Arko");
                    self.output.line(&self.output.warn(&format!(
                        "Stopping {}.",
                        plural(stopped, "worker", "workers")
                    )));
                    return TurnEnd::Stopped;
                }
            }
        }
    }

    /// The user's message with project instructions and unread operator notes,
    /// and whether the turn may end without a reply (see `reply_optional`),
    /// which its opening says. arko injects worker news from its mailbox when
    /// the run continues. Recovery keeps the existing prompt.
    pub(crate) fn compose(&mut self, prompt: Prompt) -> (String, bool) {
        let opening = prompt.opening();
        // (Before the message takes what the user wrote.)
        let reply_optional = self.reply_optional(&prompt);
        let message = match prompt {
            Prompt::Recover => return (String::new(), false),
            // As the agent reads it, with the questions still open.
            Prompt::User(message) => Some(self.labelled.take().unwrap_or(message)),
            Prompt::News { .. }
            | Prompt::Jobs(_)
            | Prompt::Unread
            | Prompt::Monitor(..)
            | Prompt::Answers => None,
        };
        let mut parts = Vec::new();
        // A new conversation that carries an earlier one over opens with its
        // brief.
        if matches!(self.conversation, Conversation::New)
            && let Some(carry) = &self.conversations.carry
        {
            parts.push(carry.brief.clone());
        }
        // (A conversation cut back to its first message starts over.)
        let starts = matches!(self.conversation, Conversation::New) || self.cut_back == Some(0);
        if starts && let Some(project) = self.project.for_main(self.settings.project_instructions) {
            parts.push(project);
        }
        if starts && let Some(kept) = self.kept.for_lead() {
            parts.push(kept);
        }
        if !self.unread.is_empty() {
            // They were posted as one-time notes too, so the run this message
            // continues would get them a second time. (The notes of the
            // user's answers are for the run alone, and still reach it.)
            let continued = match &self.conversation {
                Conversation::New => None,
                Conversation::Answered(result) => Some(result.agent_run_id),
                Conversation::Stopped(run) => Some(run.result.agent_run_id),
            };
            if let Some(run) = continued {
                self.workflow().skip_one_time_notes(run);
            }
        }
        if !self.unread.is_empty() {
            let unread = std::mem::take(&mut self.unread);
            self.feed.notes_sent(&typed_parts(&unread));
            // Their images go too, before the message's own, and their files
            // go once no note waiting in another conversation has them.
            let loaded = crate::blocking(|| {
                let loaded = crate::unread::load_each(&self.session.dir, &unread);
                let waiting = self
                    .conversations
                    .list
                    .iter()
                    .flat_map(|record| &record.unread);
                crate::unread::sweep(&self.session.dir, waiting);
                loaded
            });
            // Each note ends with how many of the images are its own, as the
            // workflow's notes the agent reads do, so the agent, and the
            // transcript once restored, can tell whose they are. The section
            // says so first, where no note's words can.
            let mut images = Vec::new();
            let notes: Vec<String> = loaded
                .into_iter()
                .map(|(text, own)| {
                    let line = crate::attachments::images_line(own.len());
                    images.extend(own);
                    format!("- {}", format!("{text}\n{line}").replace('\n', "\n  "))
                })
                .collect();
            self.pending_images.splice(0..0, images);
            parts.push(format!(
                "# What I typed during your last turn, which you didn't get to read\n\n{}\n\n{}",
                crate::attachments::NOTES_COUNTED,
                notes.join("\n")
            ));
        }
        if std::mem::take(&mut self.switched) {
            let running = self
                .crew
                .as_ref()
                .map(|crew| crew.running())
                .unwrap_or_default();
            let named = match running.as_slice() {
                [] => None,
                [one] => Some(format!(
                    "Worker {one} is still running from earlier in this session. Its reports and messages"
                )),
                [rest @ .., last] => Some(format!(
                    "Workers {} and {last} are still running from earlier in this session. Their reports and messages",
                    rest.join(", ")
                )),
            };
            if let Some(named) = named {
                parts.push(format!(
                    "# Workers already running\n\n{named} come to you in this conversation."
                ));
            }
        }
        if let Some(notice) = &self.unoffered {
            parts.push(format!("# Session capabilities\n\n{notice}"));
        }
        if let Some(stopped) = self.interrupted_jobs() {
            parts.push(stopped);
        }
        if let Some(opening) = opening {
            parts.push(opening.message(reply_optional));
        }
        let message = match message {
            Some(message) if parts.is_empty() => message,
            Some(message) => {
                parts.push(format!("# My message\n\n{message}"));
                parts.join("\n\n")
            }
            None => parts.join("\n\n"),
        };
        (message, reply_optional)
    }

    /// The main agent's background jobs that were running when Arko last
    /// stopped or quit, which don't start again, for the first message of
    /// their conversation since, once per session. (Another conversation's
    /// message leaves them for theirs.)
    fn interrupted_jobs(&mut self) -> Option<String> {
        // (A new conversation has no jobs yet.)
        let run = match &self.conversation {
            Conversation::New => return None,
            Conversation::Answered(result) => result.agent_run_id,
            Conversation::Stopped(run) => run.result.agent_run_id,
        };
        if self.interrupted_told {
            return None;
        }
        let jobs: Vec<_> = self
            .background
            .manager()?
            .interrupted_at_open()
            .into_iter()
            .filter(|job| job.owner == run)
            .collect();
        if jobs.is_empty() {
            return None;
        }
        self.interrupted_told = true;
        Some(format!(
            "# Background jobs\n\n{}",
            stopped_jobs_words(&jobs)
        ))
    }

    /// Closes the session's jobs for Arko's exit, so no job starts or moves
    /// to the background from now on, and returns those that report only to
    /// a worker (its monitors and moved calls). They stop with its run as
    /// the workers stop, before the jobs are saved as they end, so the next
    /// session never lists them, and [`Self::tell_workers_of_jobs`] tells the
    /// workers once they have stopped ([`Crew::shutdown_and`]). Closed first,
    /// the list can't miss a start. (A worker's commands run until Arko's
    /// jobs stop, and the next session tells it of them, see
    /// [`Self::tell_workers_of_stopped_jobs`].)
    pub(crate) fn close_jobs_for_workers(&self) -> Vec<arko_agents::terminal::JobInfo> {
        let Some(manager) = self.background.manager() else {
            return Vec::new();
        };
        // (The manager's lock is held while a job starts, so off the
        // runtime. Every job running counts as known, so the close always
        // goes through, and one that starts meanwhile is known at the next
        // try.)
        crate::blocking(|| {
            let mut known: Vec<uuid::Uuid> = Vec::new();
            while let Err(running) = manager.close(&known) {
                known = running.iter().map(|job| job.job_id).collect();
            }
            manager
                .jobs()
                .into_iter()
                .filter(|job| !matches!(job.kind, arko_agents::terminal::JobKind::Command))
                .collect()
        })
    }

    /// Each worker whose background jobs were running when Arko last stopped
    /// or quit is told which, as the main agent is in its first message
    /// ([`Self::interrupted_jobs`]). A worker relaunched with the session
    /// reads it at its first step, and one that isn't when it runs again.
    fn tell_workers_of_stopped_jobs(&self, workflow: &Workflow) {
        if let Some(manager) = self.background.manager() {
            self.tell_workers_of_jobs(workflow, manager.interrupted_at_open());
        }
    }

    /// Tells each worker which of `jobs`, the jobs Arko's closing stops, are
    /// its own, in a note for its run. A note is posted once, keyed by its
    /// first job, so the workflow opened again in this process tells no one
    /// twice.
    pub(crate) fn tell_workers_of_jobs(
        &self,
        workflow: &Workflow,
        jobs: Vec<arko_agents::terminal::JobInfo>,
    ) {
        let runs = workflow.subagents();
        let mut stopped: Vec<(&arko_workflows::subagents::SubagentRecord, Vec<_>)> = Vec::new();
        for job in jobs {
            let Some(run) = runs.iter().find(|run| run.run_id == job.owner) else {
                continue;
            };
            match stopped
                .iter_mut()
                .find(|(worker, _)| worker.run_id == run.run_id)
            {
                Some((_, jobs)) => jobs.push(job),
                None => stopped.push((run, vec![job])),
            }
        }
        crate::blocking(|| {
            for (worker, jobs) in stopped {
                let note = Note::new(stopped_jobs_words(&jobs))
                    .source(NoteSource::Host)
                    .to([worker.agent.clone()])
                    .for_run(worker.run_id);
                if let Err(error) = workflow.post_note_once(jobs[0].job_id, note) {
                    log::warn!(
                        "could not tell {} which of its jobs stopped: {error}",
                        worker.handle
                    );
                }
            }
        });
    }

    /// After a failed turn, the stopped jobs its message named are named
    /// again by the next message, unless the conversation holds that
    /// message (the model may have read it).
    pub(crate) fn tell_stopped_jobs_again(&mut self, told: bool) {
        let task = match &self.conversation {
            Conversation::New => None,
            Conversation::Answered(result) => result.task().ok(),
            Conversation::Stopped(run) => run.result.task().ok(),
        };
        let held = task.is_some_and(|task| {
            task.conversation
                .messages
                .iter()
                .flat_map(|message| &message.content)
                .filter_map(arko_ai::Content::as_text)
                .any(|text| text.contains(STOPPED_JOBS))
        });
        if told && !held {
            self.interrupted_told = false;
        }
    }

    /// Keeps the notes the run never read for the agent. After a reply
    /// (`now`) a new turn takes them to it at once, and that turn starting
    /// is all the user needs to see. After a stop or a failure they wait
    /// for the next message, which the user is told.
    pub(crate) fn keep_unread(&mut self, unread: Vec<(String, Vec<arko_ai::Image>)>, now: bool) {
        if unread.is_empty() {
            return;
        }
        if !now {
            self.say(
                Level::Info,
                "  (your pending messages go with your next one)",
            );
        }
        // (Their images are saved, to go with the next message too.)
        let dir = self.session.dir.clone();
        let kept: Vec<crate::unread::Unread> = crate::blocking(|| {
            unread
                .into_iter()
                .map(|(text, images)| crate::unread::keep(&dir, text, &images))
                .collect()
        });
        self.unread.extend(kept);
    }

    /// The user stops the turn, whose stop is `stop` so far. The warning
    /// goes up the first time, and the main agent's runs are stopped until
    /// one's stop begins.
    pub(crate) fn stop(&self, workflow: &Workflow, stop: TurnStop) -> TurnStop {
        if stop == TurnStop::Stopping {
            return stop;
        }
        if stop == TurnStop::NotAsked {
            let running = self.crew.as_ref().map_or(0, |crew| crew.running().len());
            let text = if running == 0 {
                "  Stopping the turn…".to_string()
            } else {
                format!(
                    "  Stopping the turn… (the workers go on, and /stop-workers stops {})",
                    if running == 1 { "it" } else { "them" }
                )
            };
            self.output.echo(&self.output.warn(&text));
            // (The clients show "Stopped the turn." in its place once it has.)
            self.feed.turn_stopping(&text);
        }
        if self.stop_main(workflow) {
            TurnStop::Stopping
        } else {
            TurnStop::Wanted
        }
    }

    /// Stops the main agent's runs. Whether any run's stop began, which none
    /// does before the turn's run has started.
    fn stop_main(&self, workflow: &Workflow) -> bool {
        workflow
            .stop_agent(
                MAIN,
                StopRequest::operator("the user stopped the turn"),
                RunStopIntent::Relaunch,
            )
            .is_ok_and(|runs| !runs.is_empty())
    }

    /// The current conversation takes the name of `words`, the new first
    /// message of a conversation cut back to its first.
    pub(crate) fn retitle(&mut self, words: Option<String>) {
        let Some(words) = words else {
            return;
        };
        let first = self.conversations.current == Some(0);
        if let Some(record) = self.conversations.current_mut() {
            record.title = conversations::title_of(&words);
            // Saved first, because a name kept for the old words is not shown once
            // the title says they changed, by any process that reads it.
            self.save_conversations();
            // A model's name was of the message that is gone, so the runs for it
            // end (also those of this session in an earlier harness that
            // are still going) and the new message is named in its place.
            if first {
                self.naming.cancel(&self.session.dir);
                self.session.clear_generated_name();
                self.name_by_model(&words);
            }
            self.publish_conversations();
            self.publish_title();
        }
    }

    /// Keep the same workflow after a failed turn so its workers keep running.
    pub(crate) fn recover_after_error(&mut self, workflow: &Workflow) {
        self.track_conversations();
        self.conversation = conversation_of(workflow, self.conversations.current_run());
        if matches!(self.conversation, Conversation::New) {
            // Its cache is of a conversation that's gone.
            lock(&self.stats).set_cache(None);
            self.say(
                Level::Info,
                "This conversation can't go on, so your next message starts it over, without what was said before.",
            );
        }
    }

    pub(crate) async fn flush_printer(&self) {
        if let Some((control, _)) = &self.printer {
            let (done, flushed) = oneshot::channel();
            if control.send(Control::Flush(done)).is_ok() {
                let _ = tokio::time::timeout(Duration::from_secs(5), flushed).await;
            }
        }
    }

    /// What the session has cost, meaning the main agent's runs and the workers'.
    pub(crate) fn spent(&self) -> f64 {
        self.workflow().context().budget.total_spent()
    }

    pub(crate) fn footer(&self, spent_before: f64, started: Instant) {
        let spent = self.spent();
        let stats = self.stats.lock().unwrap().clone();
        let mut parts = vec![format!("{:.0} s", started.elapsed().as_secs_f64())];
        if spent > 0.0 {
            parts.push(cost_part((spent - spent_before).max(0.0), spent));
        }
        if let Some(tokens) = stats.context_tokens {
            parts.push(format!(
                "context {}",
                remote::protocol::tokens(tokens as u64)
            ));
        }
        let running = self.crew.as_ref().map_or(0, |crew| crew.running().len());
        if running > 0 {
            parts.push(format!("{} running", plural(running, "worker", "workers")));
        }
        let parts = parts.join(" · ");
        let line = match &stats.plan_usage {
            Some(plan) => format!("{parts} · {plan}"),
            None => parts.clone(),
        };
        self.output.echo(&self.output.dim(&format!("── {line} ──")));
        self.feed.turn_ended(&parts, stats.plan_usage.as_deref());
    }
}

/// What the turn's footer says of cost, such as `$0.42 (session $4,007.05)`.
/// Both amounts read as dollars do everywhere else, and a turn under half a
/// cent is `< $0.01`.
fn cost_part(turn: f64, session: f64) -> String {
    format!(
        "{} (session {})",
        crate::cache_timer::dollars(turn),
        remote::protocol::dollars(session)
    )
}

/// The latest reply of the conversation whose latest run is `result`. A turn
/// Arko started for news may have ended without one, so it can be an earlier
/// turn's, which the run's saved conversation holds.
pub(crate) fn last_reply(result: &AgentResult) -> Option<String> {
    let summary = result.summary.trim();
    if !summary.is_empty() {
        return Some(summary.to_string());
    }
    let task = result.task().ok()?;
    remote::last_reply(
        &task.conversation.messages,
        task.agent_config.tool_config.ends_task_with_text(),
    )
}

/// Where the conversation whose latest run is `run` stands, meaning stopped (or
/// interrupted), answered, or neither (no run yet, or one that can't go
/// on, since the next message starts one).
pub(crate) fn conversation_of(workflow: &Workflow, run: Option<uuid::Uuid>) -> Conversation {
    let Some(latest) = run.and_then(|run| workflow.agent_result(run)) else {
        return Conversation::New;
    };
    if let Some(run) = workflow
        .stopped_runs()
        .into_iter()
        .find(|run| run.result.agent_run_id == latest.agent_run_id)
    {
        return Conversation::Stopped(run);
    }
    // A run paused at an error goes on with the next message, in the same
    // conversation, whatever paused it (a usage limit with no known reset,
    // say).
    let paused_at_error = latest.status == AgentRunStatus::Paused
        && latest.task().is_ok_and(|task| {
            matches!(
                arko_workflows::policy::AgentPause::of(&task.current_state),
                Some(arko_workflows::policy::AgentPause::ErrorRecovery { .. })
            )
        });
    if latest.status == AgentRunStatus::Completed || paused_at_error {
        Conversation::Answered(latest)
    } else {
        Conversation::New
    }
}

/// What the user typed of each of `notes`, as the transcript shows them
/// (without their attachments block).
fn typed_parts(notes: &[crate::unread::Unread]) -> Vec<String> {
    notes
        .iter()
        .map(|note| crate::attachments::typed(&note.text).to_string())
        .collect()
}

/// The command `text` is, if it is one, meaning a command's name, alone or with
/// what it takes, as the registry ([`commands::find`]) says. That holds for
/// the commands that also run while the agent works ([`LIVE_COMMANDS`]), so
/// a line such as `/handover extra` is refused as an unknown command, with
/// its text kept, rather than run.
pub(crate) fn command(text: &str) -> Option<&str> {
    commands::find(text).map(|_| text)
}

/// `/remote`, alone or with what follows it.
pub(crate) fn is_remote_command(text: &str) -> bool {
    text == "/remote" || text.starts_with("/remote ")
}

/// What the line prompt says of the devices that ask to open the web page,
/// with how to answer.
pub(crate) fn device_requests(requests: &[remote::DeviceRequest]) -> String {
    if let [request] = requests {
        return format!(
            "{}. /remote allow lets it in, and /remote deny turns it away.",
            request.asks()
        );
    }
    let mut lines = vec![format!(
        "{} devices ask to open the web page. /remote allow N lets one in, and /remote deny N turns it away.",
        requests.len()
    )];
    lines.extend(
        requests
            .iter()
            .map(|request| format!("  {}  {}", request.id, request.named())),
    );
    lines.join("\n")
}

/// Prints at the line prompt each device that asks to open the web page, as
/// it asks. The full-screen view and an app show them from the status.
pub(crate) fn follow_devices(
    pairing: Arc<remote::Pairing>,
    output: Arc<Output>,
) -> tokio::task::JoinHandle<()> {
    let mut changes = pairing.changes();
    tokio::spawn(async move {
        let mut told = 0;
        loop {
            let waiting = pairing.requests();
            let newest = waiting.iter().map(|request| request.id).max();
            if let Some(newest) = newest.filter(|newest| *newest > told) {
                told = newest;
                if output.at_line_prompt() {
                    let output = output.clone();
                    // (A write to the terminal may wait.)
                    let _ = tokio::task::spawn_blocking(move || {
                        output.line(&output.warn(&device_requests(&waiting)));
                    })
                    .await;
                }
            }
            if changes.changed().await.is_err() {
                break;
            }
        }
    })
}

/// The link `/remote qr` shows, meaning the first other devices can open, or the
/// one on `interface` (a name or an address). `Err` with what to tell the
/// user when there is none, of a server on `addr`.
pub(crate) fn qr_link<'a>(
    links: &'a [remote::Link],
    interface: &str,
    addr: std::net::SocketAddr,
) -> Result<&'a remote::Link, String> {
    let mut others = links.iter().filter(|link| !link.loopback);
    let link = if interface.is_empty() {
        others.next()
    } else {
        others.find(|link| link.is(interface))
    };
    link.ok_or_else(|| {
        if links.iter().all(|link| link.loopback) {
            format!(
                "Only this machine can open the page (it listens on {addr}), so there is no QR code. /remote 0.0.0.0 serves it to the network's devices."
            )
        } else {
            format!(
                "The page has no link on `{interface}`. Its links are on {}.",
                remote::link_names(links)
            )
        }
    })
}

/// Where a link leads, as the terminal says it, such as ` (ens33, LAN)`.
pub(crate) fn place(link: &remote::Link) -> String {
    link.interface
        .as_ref()
        .map(|name| format!(" ({name}, {})", link.kind.label()))
        .unwrap_or_default()
}

/// Shows `session`'s name as its folder holds it now, in `gauges`' status.
/// For work done off the session's own thread (a model's name arriving).
pub(crate) fn publish_title_from_disk(session: &Session, gauges: &Gauges) {
    let Ok(settings) = session.load_settings() else {
        return;
    };
    let conversations = conversations::Conversations::load(&session.dir).unwrap_or_default();
    *lock(&gauges.title) = crate::sessions::title(session, &conversations, &settings);
    gauges.touch();
}

/// The commands that change a setting while the session runs, which take
/// an argument, meaning `/outside`, `/model`, `/handover`, `/handover-at`, `/keys`.
/// And `/message`, `/approve` and `/reject`, which work while the agent
/// works too.
pub(crate) const LIVE_COMMANDS: [&str; 33] = [
    "/outside",
    "/daybreak",
    "/model",
    "/handover",
    "/handover-at",
    "/context-window",
    "/keys",
    "/openrouter",
    "/chatgpt",
    "/session-names",
    "/text-replies",
    "/tools",
    "/cc-compact",
    "/project-instructions",
    "/builtin-skills",
    "/background-after",
    "/monitor-wakes",
    "/keep-warm",
    "/worker-models",
    "/worker-billing",
    "/api-budget",
    "/worker-depth",
    "/worker-retry-cap",
    "/peer-messages",
    "/message-copies",
    "/extensions",
    "/profiles",
    "/jobs",
    "/notes",
    "/mcp",
    "/approve",
    "/reject",
    "/message",
];

/// What Ctrl+B (or the page's Move to background) says when nothing can
/// move.
pub(crate) const NOTHING_TO_MOVE: &str = "Nothing is running that can move to the background.";

/// What a turn the user stopped says once it has.
const STOPPED: &str = "Stopped the turn.";

/// Where the user's stop of the turn running is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnStop {
    /// None was asked.
    NotAsked,
    /// Asked before the main agent's run started, so it's asked again every
    /// [`STOP_AGAIN`] until the run's stop begins or the turn ends.
    Wanted,
    /// The run's stop began.
    Stopping,
}

/// How often a stop asked before the turn's run started is asked again.
const STOP_AGAIN: Duration = Duration::from_millis(100);

/// What an agent is told of its background jobs that stopped with the last
/// Arko, before their lines.
const STOPPED_JOBS: &str = "Arko was closed, so these background jobs of yours stopped, and they don't start again on their own. Start again any you still need.";

/// [`STOPPED_JOBS`] with a line for each of `jobs`.
fn stopped_jobs_words(jobs: &[arko_agents::terminal::JobInfo]) -> String {
    let lines: Vec<String> = jobs
        .iter()
        .map(|job| {
            let id = job.job_id.to_string();
            let id = &id[..8];
            match &job.kind {
                arko_agents::terminal::JobKind::Call { tool_name } => {
                    format!("- your {tool_name} call (job {id}…)")
                }
                arko_agents::terminal::JobKind::Monitor(info) => {
                    let kind = match info.lifetime {
                        arko_agents::terminal::MonitorLifetime::Standing => "standing monitor",
                        arko_agents::terminal::MonitorLifetime::Session => "session monitor",
                        _ => "monitor",
                    };
                    format!(
                        "- the {kind} of `{}` ({}, job {id}…)",
                        jobs_label(&job.label),
                        crate::jobs::watching(&info.trigger, true)
                    )
                }
                _ if job.label.trim().is_empty() => format!("- a command (job {id}…)"),
                _ => format!("- `{}` (job {id}…)", jobs_label(&job.label)),
            }
        })
        .collect();
    format!("{STOPPED_JOBS}\n{}", lines.join("\n"))
}

/// A job's command or tool as `/jobs` shows it, on one line.
fn jobs_label(label: &str) -> String {
    crate::jobs::label(label)
}

/// What the user is told of when shell commands move to the background,
/// after `after` seconds (0 means never).
pub(crate) fn background_after_text(after: u64) -> String {
    match after {
        0 => format!(
            "Shell commands and other long calls stay in the foreground until they finish, and a command's timeout_seconds defaults to {} s.",
            shell::default_timeout(0)
        ),
        after => format!(
            "A shell command or another long call (an MCP tool, index_create) still running after {} moves to the background, where it goes on as a job, and a command's timeout_seconds defaults to {} s.",
            shell::background_after_words(after),
            shell::default_timeout(after)
        ),
    }
}

/// What the user is told of a handover asked for, or of a compaction when
/// the main agent `compacts` in Claude Code.
pub(crate) fn handover_text(asked: handover::Asked, compacts: bool) -> &'static str {
    match (asked, compacts) {
        (handover::Asked::Now, false) => {
            "The main agent hands over at its next step. It writes a report of its work, then goes on from the report in a fresh conversation."
        }
        (handover::Asked::Next, false) => {
            "The main agent hands over when your next message starts its turn. It writes a report of its work first, then goes on from the report in a fresh conversation."
        }
        (handover::Asked::Already, false) => "A handover is under way already.",
        (handover::Asked::Now, true) => {
            "Claude Code compacts the main agent's conversation at its next step, and the agent goes on from Claude Code's summary."
        }
        (handover::Asked::Next, true) => {
            "Claude Code compacts the main agent's conversation when your next message starts its turn, and the agent goes on from Claude Code's summary with your message."
        }
        (handover::Asked::Already, true) => "A compaction is under way already.",
    }
}

/// `/openrouter`'s words, when the line is that command, which the session
/// runs where it can wait.
pub(crate) fn openrouter_words(text: &str) -> Option<&str> {
    split_live_command(text)
        .filter(|(name, _)| *name == "/openrouter")
        .map(|(_, argument)| argument)
}

/// A live command, alone or with its argument (after a space or a tab), meaning
/// the command and the argument.
pub(crate) fn split_live_command(text: &str) -> Option<(&str, &str)> {
    let (name, argument) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    LIVE_COMMANDS
        .contains(&name)
        .then_some((name, argument.trim()))
}

/// Prints through `to`, and keeps a copy of the lines of a command's output,
/// for the remote page.
pub(crate) struct Tee {
    pub(crate) to: Arc<Output>,
    /// Each line, with its level.
    pub(crate) lines: Arc<Mutex<Vec<TeeLine>>>,
}

/// A line a [`Tee`] kept, with its level.
pub(crate) type TeeLine = (Option<Level>, String);

impl ui::Printer for Tee {
    fn print(&mut self, text: String) -> Result<(), ()> {
        let text = text.strip_suffix('\n').unwrap_or(&text);
        // (The feed gets the whole output when the command ends.)
        if self.to.in_color() {
            self.to.echo(text);
        } else {
            self.to.echo(&remote::plain(text));
        }
        lock(&self.lines).push((Output::level_of(text), text.to_string()));
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::agents::{AgentSettings, Effort, ModelSettings, resolve_model};
    use crate::cli::*;
    use crate::credentials::Need;
    use crate::inputs::*;
    use crate::options::{Options, SessionChoice};
    use crate::prompter::{McpApproval, NoPrompter, Prompter};
    use crate::providers::Failure;
    use crate::shell::WindowsShell;
    use crate::start::*;
    use clap::Parser;

    /// A new folder in the home directory, for the writes outside access
    /// decides, removed when dropped. The temporary directories won't do,
    /// as the agents may write there with outside access off.
    #[cfg_attr(not(unix), allow(dead_code))]
    struct OutsideDir(PathBuf);

    impl OutsideDir {
        fn new() -> Self {
            let home = std::env::home_dir().expect("a home directory");
            Self(home.join(format!(
                "arko-outside-test-{}",
                uuid::Uuid::new_v4().simple()
            )))
        }
    }

    impl Drop for OutsideDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The live settings' end-to-end tests, in their own file. Most run
    /// only on Unix, so their helpers go unused elsewhere.
    #[cfg_attr(not(unix), allow(dead_code))]
    mod live {
        use super::*;
        include!("live_tests.rs");
    }

    /// Sessions started in a general folder, in their own file.
    mod general_folder_sessions {
        use super::*;
        include!("general_writes/session_tests.rs");
    }

    /// Sessions that run code, in their own file.
    #[cfg(feature = "code-mode")]
    mod code_mode_sessions {
        use super::*;
        include!("code_mode_session_tests.rs");
    }

    #[tokio::test]
    async fn tools_switch_refuses_an_unknown_mode_and_explains_chat() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        assert!(harness.live_command("/tools direct", Source::Terminal));
        assert!(
            shown(&harness.feed)
                .iter()
                .any(|(_, text, _)| text == "Use /tools classic, /tools both or /tools code.")
        );
        harness.settings.mode = Mode::Chat;
        assert!(harness.live_command("/tools", Source::Terminal));
        assert!(
            shown(&harness.feed)
                .iter()
                .any(|(_, text, _)| text == "Session tools are classic. Chat has no tools.")
        );
        assert!(harness.live_command("/tools classic", Source::Terminal));
        assert!(
            shown(&harness.feed)
                .iter()
                .any(|(_, text, _)| text == "Chat has no tools to change.")
        );
        assert_eq!(harness.settings.tools, crate::code_mode::Tools::Classic);
        assert!(harness.settings.tools_pending.is_empty());
    }

    #[cfg(not(feature = "code-mode"))]
    #[tokio::test]
    async fn tools_switch_refuses_code_when_it_isnt_built() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        for (i, command) in ["/tools both", "/tools code"].into_iter().enumerate() {
            assert!(harness.live_command(command, Source::Terminal));
            assert_eq!(
                shown(&harness.feed)
                    .iter()
                    .filter(|(_, text, _)| text == "This build of Arko has no code mode.")
                    .count(),
                i + 1
            );
            assert_eq!(harness.settings.tools, crate::code_mode::Tools::Classic);
            assert!(harness.settings.tools_pending.is_empty());
        }
    }

    /// The end-to-end tests of commands moving to the background, in their
    /// own file. Most run only on Unix.
    #[cfg_attr(not(unix), allow(dead_code))]
    mod background {
        use super::*;
        include!("background_tests.rs");
    }

    /// `/model`'s end-to-end tests, in their own file.
    mod model {
        use super::*;
        include!("model_tests.rs");
    }

    /// The end-to-end tests of switching the main agent's model in a
    /// started conversation, and of `/new continue`, in their own file.
    mod switching {
        use super::*;
        include!("switch_tests.rs");
    }

    /// The end-to-end tests of what becomes of what the user sends, in
    /// their own file.
    mod sends {
        use super::*;
        include!("sending_tests.rs");
    }

    /// The end-to-end tests of the files the web page sends, in their own
    /// file.
    mod attachments {
        use super::*;
        include!("attachments_tests.rs");
    }

    /// `/keys`'s end-to-end tests, in their own file.
    mod api_keys {
        use super::*;
        include!("keys_tests.rs");
    }

    /// `/openrouter`'s end-to-end tests, in their own file.
    mod openrouter {
        use super::*;
        include!("openrouter_tests.rs");
    }

    /// What linked workers hear of each other's ends, and a worker of its
    /// stopped jobs, end to end, in their own file.
    mod peer_notices {
        use super::*;
        include!("peer_tests.rs");
    }

    /// How a failed turn and a failed worker show, end to end, in their own
    /// file.
    mod failed_turns {
        use super::*;
        include!("failed_turn_tests.rs");
    }

    /// `/resume`'s end-to-end tests, in their own file.
    mod resume {
        use super::*;
        include!("resume_tests.rs");
    }

    /// The built-in skills' end-to-end tests, in their own file.
    mod built_in_skills {
        use super::*;
        include!("builtin_skill_tests.rs");
    }

    /// The end-to-end tests of the skills agents save, in their own file.
    mod agent_skills {
        use super::*;
        include!("skill_tests.rs");
    }

    /// Text replies' end-to-end tests, in their own file.
    mod text_replies {
        use super::*;
        include!("text_reply_tests.rs");
    }

    /// What agents in Claude Code do at the handover size, end to end, in
    /// its own file.
    mod cc_compact {
        use super::*;
        include!("cc_compact_tests.rs");
    }

    /// The project instructions' end-to-end tests, in their own file.
    mod project_instructions {
        use super::*;
        include!("project_tests.rs");
    }

    /// A worker's model, effort and profile, end to end, in its own file.
    mod worker_choice {
        use super::*;
        include!("worker_choice_tests.rs");
    }

    /// Workers that start workers, end to end, in their own file.
    mod nested_workers {
        use super::*;
        include!("nested_worker_tests.rs");
    }

    /// Continuing a worker whose prompt cache expired, end to end, in
    /// their own file.
    mod worker_cache {
        use super::*;
        include!("worker_cache_tests.rs");
    }

    /// File editing's end-to-end tests, in their own file.
    mod edit_file {
        use super::*;
        include!("edit_file_tests.rs");
    }

    /// The user's messages while the agent waits for an answer, end to
    /// end, in their own file.
    mod question_messages {
        use super::*;
        include!("question_message_tests.rs");
    }

    /// An agent that reads every file it can and calls the web page's API
    /// can't approve its own request, in its own file.
    #[cfg(unix)]
    mod approval_attack {
        use super::*;
        include!("approval_attack_tests.rs");
    }

    /// The web page's codes and cookies reach nothing an agent reads, in its
    /// own file.
    #[cfg(unix)]
    mod remote_secrets {
        use super::*;
        include!("remote_secrets_tests.rs");
    }

    /// What the model is sent, measured (an ignored test), in its own file.
    #[cfg(unix)]
    mod request_sizes {
        use super::*;
        include!("request_size_tests.rs");
    }

    /// `--handover-at` takes what `/handover-at` takes (950k, 950K, 950000,
    /// 950,000, 950_000, 0.95M) and refuses what it refuses, and a new
    /// session's agents, the main one and the workers, start with it.
    #[test]
    fn the_handover_flag_takes_what_the_command_takes() {
        let parse = |size: &str| Args::try_parse_from(["arko", "--handover-at", size]);
        for size in [
            "950k", "950K", "950000", "950,000", "950_000", "0.95M", "0.95m",
        ] {
            assert_eq!(parse(size).unwrap().handover_at, Some(950_000), "{size}");
        }
        assert_eq!(parse("1.2M").unwrap().handover_at, Some(1_200_000));
        assert!(parse("5k").unwrap_err().to_string().contains("too small"));
        for size in ["950 k", "0.95x", "lots"] {
            let error = parse(size).unwrap_err().to_string();
            assert!(
                error.contains("isn't a number of tokens"),
                "{size}: {error}"
            );
        }
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().to_str().unwrap();
        let args =
            Args::try_parse_from(["arko", "-m", "cc:opus", "-C", dir, "--handover-at", "300k"])
                .unwrap();
        let (settings, _) =
            new_settings(&args.options().unwrap(), &Default::default(), &NoPrompter).unwrap();
        assert_eq!(settings.main.handover_at, Some(300_000));
        assert_eq!(settings.worker.handover_at, Some(300_000));
        // The size is the user's, set for the main agent as /handover-at
        // sets it, and given for the workers on their model.
        assert_eq!(settings.main_handover_at, Some(300_000));
        assert!(settings.worker_sizes.models.is_empty());
        assert_eq!(
            settings.worker_sizes.given,
            std::collections::BTreeMap::from([("cc:claude-opus-5-5".to_string(), 300_000)])
        );
        assert_eq!(settings.workers_handover_at, None);
        // Each agent's size is held at 95% of what its model accepts.
        let args = Args::try_parse_from([
            "arko",
            "-m",
            "cc:opus",
            "--worker-model",
            "luna",
            "--openai-auth",
            "api-key",
            "-C",
            dir,
            "--handover-at",
            "2000k",
        ])
        .unwrap();
        let (settings, _) =
            new_settings(&args.options().unwrap(), &Default::default(), &NoPrompter).unwrap();
        assert_eq!(settings.main.handover_at, Some(950_000));
        let luna = agents::max_handover(
            &resolve_model("luna").unwrap(),
            settings.openai_auth,
            &arko_ai::ChatGptWindows::default(),
        );
        assert_eq!(settings.worker.handover_at, luna);
        assert!(luna < Some(950_000));
    }

    /// `--no-builtin-skills` and `--no-builtin-skill` become the options that
    /// leave out the built-in skills, and a name no skill has is refused
    /// with the names there are.
    #[test]
    fn the_flags_leave_out_built_in_skills() {
        let parse = |words: &[&str]| {
            Args::try_parse_from(std::iter::once("arko").chain(words.iter().copied()))
        };
        let plain = parse(&[]).unwrap().options().unwrap();
        assert_eq!(
            (plain.builtin_skills, plain.builtin_skills_off),
            (None, None)
        );
        let all = parse(&["--no-builtin-skills"]).unwrap().options().unwrap();
        assert_eq!(
            (all.builtin_skills, all.builtin_skills_off),
            (Some(false), None)
        );
        let both = ["ui-taste".to_string(), "prose".to_string()];
        for words in [
            vec![
                "--no-builtin-skill",
                "ui-taste",
                "--no-builtin-skill",
                "prose",
            ],
            vec!["--no-builtin-skill=ui-taste,prose"],
        ] {
            let some = parse(&words).unwrap().options().unwrap();
            assert_eq!(some.builtin_skills, None);
            assert_eq!(
                some.builtin_skills_off.as_deref(),
                Some(&both[..]),
                "{words:?}"
            );
        }
        // A typo, and names an older version had.
        for unknown in ["pros", "user-facing-prose", "arko-taste", "ponytail"] {
            let error = parse(&["--no-builtin-skill", unknown])
                .unwrap_err()
                .to_string();
            assert!(error.contains(unknown), "{error}");
            assert!(
                error.contains("prose") && error.contains("ui-taste"),
                "{error}"
            );
        }
    }

    /// The flags become the session's options, meaning which session, each pair of
    /// flags as yes, no or neither, -p's message as a new session's title,
    /// and whether someone takes part at the terminal.
    #[test]
    fn the_flags_become_the_sessions_options() {
        let options = |words: &[&str], terminal: bool| {
            Args::try_parse_from(std::iter::once("arko").chain(words.iter().copied()))
                .unwrap()
                .options_at(terminal)
        };
        let new = options(&[], true).unwrap();
        assert_eq!(new.session, SessionChoice::New);
        assert!(new.interactive && !new.one_shot);
        assert_eq!(
            (new.cache_1h, new.cc_compact, new.text_replies),
            (None, None, None)
        );
        assert_eq!(new.worker_project_instructions, None);
        assert_eq!(
            options(&["-c"], true).unwrap().session,
            SessionChoice::ContinueLatest
        );
        assert_eq!(
            options(&["--resume", "abc"], true).unwrap().session,
            SessionChoice::Resume("abc".into())
        );
        let flags = options(
            &[
                "--no-cache-1h",
                "--cc-compact",
                "--no-worker-project-instructions",
                "--text-replies",
            ],
            false,
        )
        .unwrap();
        assert_eq!(flags.cache_1h, Some(false));
        assert_eq!(flags.cc_compact, Some(true));
        assert_eq!(flags.worker_project_instructions, Some(false));
        assert_eq!(flags.text_replies, Some(true));
        assert!(!flags.interactive, "no terminal and no web page");
        assert!(options(&["--hide-thinking"], true).unwrap().hide_thinking);
        let one_shot = options(&["-p", "Count the files."], true).unwrap();
        assert!(one_shot.one_shot && !one_shot.interactive);
        assert_eq!(one_shot.title.as_deref(), Some("Count the files."));
        // The web page has text replies, but no one at the terminal to ask.
        let remote = options(&["--remote", "0.0.0.0:9000"], false).unwrap();
        assert!(!remote.interactive && text_replies_for(&remote));
        assert_eq!(remote.remote.and_then(|bind| bind.port), Some(9000));
        assert!(options(&["--remote", "nowhere:x"], false).is_err());
    }

    /// The names the flags take for an effort, a shell and the OpenAI login
    /// are the ones Arko reads elsewhere (`/model`, ARKO_SHELL,
    /// ARKO_OPENAI_AUTH), which builds without the command line read too.
    #[test]
    fn the_settings_read_the_names_the_flags_take() {
        use clap::ValueEnum;
        fn same<T: ValueEnum + std::str::FromStr + PartialEq + std::fmt::Debug>() {
            for value in T::value_variants() {
                let name = value.to_possible_value().unwrap().get_name().to_string();
                assert_eq!(name.parse::<T>().ok().as_ref(), Some(value), "{name}");
                let shouted = name.to_uppercase();
                assert_eq!(shouted.parse::<T>().ok().as_ref(), Some(value), "{shouted}");
            }
            assert!("nonsense".parse::<T>().is_err());
        }
        same::<Effort>();
        same::<WindowsShell>();
        same::<providers::OpenAiAuth>();
    }

    /// A missing credential is asked for through the prompter, and the
    /// client is made again after each answer. The prompter's refusal, or
    /// no one to ask, keeps the session from opening and says why.
    #[tokio::test]
    async fn a_missing_key_asks_the_prompter_and_retries() {
        struct Scripted {
            asked: Mutex<Vec<Need>>,
            answers: Mutex<Vec<Result<(), String>>>,
        }
        #[async_trait::async_trait]
        impl Prompter for Scripted {
            async fn need_credentials(&self, need: &Need) -> Result<(), String> {
                lock(&self.asked).push(need.clone());
                lock(&self.answers).remove(0)
            }
            async fn approve_project_mcp(&self, _: &McpApproval) -> Result<Option<bool>, String> {
                Ok(None)
            }
            fn note(&self, _: Level, _: &str) {}
        }
        let scripted = |answers: Vec<Result<(), String>>| Scripted {
            asked: Mutex::default(),
            answers: Mutex::new(answers),
        };
        let need = Need::AnthropicKey {
            model: "claude-opus-4-1".into(),
        };
        // Answered twice, and the key is there on the third try.
        let prompter = scripted(vec![Ok(()), Ok(())]);
        let mut tries = 0;
        let client = client_asking(&prompter, || {
            tries += 1;
            if tries < 3 {
                Err(Failure::Need(need.clone()))
            } else {
                Ok(LLMClient::new())
            }
        })
        .await;
        assert!(client.is_ok());
        assert_eq!(tries, 3);
        assert_eq!(*lock(&prompter.asked), [need.clone(), need.clone()]);
        // Cancelled.
        let prompter = scripted(vec![Err("cancelled".into())]);
        let error = client_asking(&prompter, || Err(Failure::Need(need.clone())))
            .await
            .err()
            .unwrap();
        assert_eq!(error, "cancelled");
        // No one to ask, so the error is what the session needs.
        let error = client_asking(&NoPrompter, || Err(Failure::Need(need.clone())))
            .await
            .err()
            .unwrap();
        assert_eq!(error, need.message());
        // Another failure isn't the prompter's.
        let prompter = scripted(Vec::new());
        let error = client_asking(&prompter, || Err(Failure::Other("broken".into())))
            .await
            .err()
            .unwrap();
        assert_eq!(error, "broken");
        assert!(lock(&prompter.asked).is_empty());
    }

    /// `--handover-at` when resuming sets both sizes, as `/handover-at`
    /// does, and the session keeps them.
    #[tokio::test]
    async fn the_handover_flag_sets_both_sizes_of_a_resumed_session() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        harness.handover_at_start(150_000);
        assert_eq!(harness.handover.at(), 150_000);
        assert_eq!(harness.handover.workers_at(), Some(150_000));
        let saved = harness.session.load_settings().unwrap();
        assert_eq!(saved.main_handover_at, Some(150_000));
        assert_eq!(saved.workers_handover_at, Some(150_000));
    }

    #[test]
    fn commands_move_to_the_background_unless_with_p() {
        let args = |line: &[&str]| {
            Args::try_parse_from(std::iter::once("arko").chain(line.iter().copied()))
                .unwrap()
                .options()
                .unwrap()
        };
        assert_eq!(background_after_for(&args(&[]), 600), 600);
        assert_eq!(background_after_for(&args(&["-c"]), 90), 90);
        assert_eq!(background_after_for(&args(&["-p", "hi"]), 600), 0);
        assert_eq!(
            background_after_for(&args(&["-p", "hi", "--background-after", "90s"]), 600),
            90
        );
        assert_eq!(
            background_after_for(&args(&["--background-after", "off"]), 600),
            0
        );
        assert!(Args::try_parse_from(["arko", "--background-after", "soon"]).is_err());
    }

    #[test]
    fn only_the_known_commands_are_commands() {
        assert_eq!(command("/cost"), Some("/cost"));
        assert_eq!(command("/outside on"), Some("/outside on"));
        assert_eq!(
            split_live_command("/outside  off "),
            Some(("/outside", "off"))
        );
        assert_eq!(command("/outsider"), None);
        assert_eq!(command("/stop-workers"), Some("/stop-workers"));
        assert_eq!(command("/workers"), Some("/workers"));
        assert_eq!(command("/usr/bin is missing"), None);
        assert_eq!(command("/cost please"), None);
        // The commands that run while the agent works take what the
        // registry says, so `/handover extra` is no command.
        assert_eq!(command("/handover"), Some("/handover"));
        assert_eq!(command("/handover extra"), None);
        for name in LIVE_COMMANDS {
            let takes = !commands::find(name).unwrap().args.is_empty();
            let line = format!("{name} extra");
            assert_eq!(command(&line).is_some(), takes, "{line}");
        }
    }

    /// The page lists the session's commands it doesn't refuse, among
    /// them the ones that change a setting while the session runs.
    #[tokio::test]
    async fn the_page_lists_the_commands_it_can_run() {
        let temp = tempfile::tempdir().unwrap();
        let (harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), false);
        let listed: Vec<&str> = commands::on_page().map(|command| command.name).collect();
        for command in commands::COMMANDS
            .iter()
            .filter(|command| command.runs == commands::Runs::Session)
        {
            assert_eq!(
                listed.contains(&command.name),
                harness.terminal_only(command.name, Source::Web).is_none(),
                "{}",
                command.name
            );
        }
        for name in LIVE_COMMANDS {
            assert!(listed.contains(&name), "{name}");
        }
    }

    /// The banner counts the workers that may run at once, one or many.
    #[tokio::test]
    async fn the_banner_counts_workers_one_or_many() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), false);
        for (most, said) in [
            (0, "no workers"),
            (1, "up to 1 parallel worker"),
            (2, "up to 2 parallel workers"),
        ] {
            harness.settings.max_workers = most;
            assert_eq!(harness.workers_summary(), said);
        }
    }

    /// A session saved before workers ran in parallel, and before the file
    /// tools and `ask_user`, keeps `run_workflow_agent`, and is told what
    /// its agents lack.
    #[test]
    fn a_session_from_before_parallel_workers_is_told_what_it_lacks() {
        let opus = ModelSettings {
            model: resolve_model("opus").unwrap().id,
            effort: Effort::High,
            fast: false,
            cache_1h: false,
            handover_at: None,
        };
        let settings = AgentSettings {
            max_workers: NO_LIMIT,
            ..AgentSettings::for_test(&opus, &opus)
        };
        let main = agents::main_config(&settings).unwrap();
        let worker = agents::worker_config(&settings).unwrap();
        let mut old = main.clone();
        old.tool_config.available_tool_names.retain(|name| {
            !crew::LEAD_TOOL_NAMES.contains(&name.as_str())
                && !agents::FILE_TOOL_NAMES.contains(&name.as_str())
                && name != ASK_USER_TOOL_NAME
                && name != message::MESSAGE_USER
        });
        old.tool_config
            .available_tool_names
            .push(RUN_WORKFLOW_AGENT_TOOL_NAME.into());
        let saved = SavedSetup {
            name: WORKFLOW_NAME.into(),
            optional_tools: Default::default(),
            configs: [(MAIN.to_string(), old)].into(),
        };
        assert_eq!(
            unoffered(&saved, &[(MAIN, &main), (WORKER, &worker)]).unwrap(),
            "This session's saved conversations and workers started without workers that run in parallel, the file tools, questions to you (ask_user), and answers to you while it works (message_user), so they get them only from their next handover (those started after /model changed the model, or by /new continue, keep theirs). New conversations (/new) and new workers have them from the start."
        );
    }

    /// A session saved before monitors is told it has none.
    #[test]
    fn a_session_from_before_monitors_is_told_it_has_none() {
        let opus = ModelSettings {
            model: resolve_model("opus").unwrap().id,
            effort: Effort::High,
            fast: false,
            cache_1h: false,
            handover_at: None,
        };
        let settings = AgentSettings::for_test(&opus, &opus);
        let main = agents::main_config(&settings).unwrap();
        let mut old = main.clone();
        old.tool_config
            .available_tool_names
            .retain(|name| !MonitorTool::NAMES.contains(&name.as_str()));
        let saved = SavedSetup {
            name: WORKFLOW_NAME.into(),
            optional_tools: Default::default(),
            configs: [(MAIN.to_string(), old)].into(),
        };
        assert_eq!(
            unoffered(&saved, &[(MAIN, &main)]).unwrap(),
            "This session's saved conversations and workers started without monitors (monitor_start), so they get them only from their next handover (those started after /model changed the model, or by /new continue, keep theirs). New conversations (/new) and new workers have them from the start."
        );
    }

    /// A session whose main agent runs in Claude Code and was made before a
    /// worker could start workers says so when it resumes, since the
    /// conversation keeps its tools, whatever the worker settings were when
    /// it was saved and are now. One on another model, which is offered the
    /// tool as it is now, and one made since, say nothing.
    #[test]
    fn a_claude_code_session_from_before_nested_workers_says_it_lacks_them() {
        let model = |name: &str| ModelSettings {
            model: providers::model_name(&resolve_model(name).unwrap()),
            effort: Effort::High,
            fast: false,
            cache_1h: false,
            handover_at: None,
        };
        let (cc, opus) = (model("cc:haiku"), model("opus"));
        let saved = |settings: &AgentSettings| SavedSetup {
            name: WORKFLOW_NAME.into(),
            optional_tools: Default::default(),
            configs: [(MAIN.to_string(), agents::main_config(settings).unwrap())].into(),
        };
        let now = AgentSettings::for_test(&cc, &cc);
        let main = agents::main_config(&now).unwrap();
        let lacks = unoffered_with(&saved(&now), &[(MAIN, &main)], false);
        assert_eq!(
            lacks.unwrap(),
            "This session's saved conversations and workers started without workers that start workers of their own (nested). Claude Code compacts them instead of handing over, so they keep what they started with. New conversations (/new) and new workers have them from the start."
        );
        // A session made since has it.
        assert_eq!(unoffered_with(&saved(&now), &[(MAIN, &main)], true), None);
        // Another model is offered the tool as it is.
        let on_opus = AgentSettings::for_test(&opus, &opus);
        let main_opus = agents::main_config(&on_opus).unwrap();
        assert_eq!(
            unoffered_with(&saved(&on_opus), &[(MAIN, &main_opus)], false),
            None
        );
        // Nothing is said when the instructions say nothing of workers that
        // start workers now (every worker on the session's model, one
        // level), since the user can't use it anyway.
        for quiet in [
            AgentSettings {
                worker_models: agents::ModelChoice::Session,
                ..AgentSettings::for_test(&cc, &cc)
            },
            AgentSettings {
                worker_depth: 1,
                ..AgentSettings::for_test(&cc, &cc)
            },
        ] {
            let main = agents::main_config(&quiet).unwrap();
            assert_eq!(
                unoffered_with(&saved(&quiet), &[(MAIN, &main)], false),
                None
            );
        }
        // A session made since, saved with every worker on the session's
        // model and changed to the main agent's choice, lacks nothing, since the
        // tool had `nested` all along.
        let session = AgentSettings {
            worker_models: agents::ModelChoice::Session,
            ..AgentSettings::for_test(&cc, &cc)
        };
        assert_eq!(
            unoffered_with(&saved(&session), &[(MAIN, &main)], true),
            None
        );
    }

    /// A session saved before workers could have a profile and a model of
    /// their own says so when it resumes, once its workers are there (the
    /// longer-ago ones say they have none).
    #[test]
    fn a_session_saved_before_worker_profiles_says_it_has_none() {
        let opus = ModelSettings {
            model: resolve_model("opus").unwrap().id,
            effort: Effort::High,
            fast: false,
            cache_1h: false,
            handover_at: None,
        };
        let settings = AgentSettings::for_test(&opus, &opus);
        let main = agents::main_config(&settings).unwrap();
        let mut old = main.clone();
        old.tool_config
            .available_tool_names
            .retain(|name| name != crew::WORKER_OPTIONS && name != crew::SAVE_WORKER_PROFILE);
        let saved = SavedSetup {
            name: WORKFLOW_NAME.into(),
            optional_tools: Default::default(),
            configs: [(MAIN.to_string(), old.clone())].into(),
        };
        assert_eq!(
            unoffered(&saved, &[(MAIN, &main)]).unwrap(),
            "This session's saved conversations and workers started without the worker profile tools (worker_options and save_worker_profile), so they get them only from their next handover (those started after /model changed the model, or by /new continue, keep theirs). New conversations (/new) and new workers have them from the start."
        );
        // Without workers at all, that is what it says instead.
        old.tool_config
            .available_tool_names
            .retain(|name| !crew::LEAD_TOOL_NAMES.contains(&name.as_str()));
        let saved = SavedSetup {
            name: WORKFLOW_NAME.into(),
            optional_tools: Default::default(),
            configs: [(MAIN.to_string(), old)].into(),
        };
        assert_eq!(
            unoffered(&saved, &[(MAIN, &main)]).unwrap(),
            "This session's saved conversations and workers started without workers that run in parallel, so they get them only from their next handover (those started after /model changed the model, or by /new continue, keep theirs). New conversations (/new) and new workers have them from the start."
        );
    }

    /// A session fin (Arko's name before) saved resumes in Arko. Its
    /// checkpoint names the workflow `fin`, and its agents' saved
    /// configurations say "You are fin", which Arko keeps for it. The main
    /// agent goes on, a worker it started continues, and a new worker
    /// starts, all as the session was saved.
    #[tokio::test]
    async fn a_session_saved_by_fin_resumes() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
        let server = ModelServer::start(Arc::new({
            let bodies = bodies.clone();
            move |_, body: String| {
                bodies.lock().unwrap().push(body.clone());
                let wait = |step| {
                    tool_call(
                        step,
                        crew::WAIT_FOR_AGENTS,
                        serde_json::json!({"timeout_seconds": 10}),
                    )
                };
                let start = |step, task| {
                    tool_call(
                        step,
                        crew::START_AGENT,
                        serde_json::json!({"agent": WORKER, "task": task}),
                    )
                };
                Box::pin(async move {
                    if body.contains("You are agent run r1") {
                        if body.contains("Count the pears too.") {
                            complete("w2", "4 pears.")
                        } else {
                            complete("w1", "3 apples.")
                        }
                    } else if body.contains("You are agent run r2") {
                        complete("w3", "2 plums.")
                    } else if body.contains("2 plums.") {
                        complete("m9", "Plums: 2.")
                    } else if body.contains("call_m7") {
                        wait("m8")
                    } else if body.contains("Count the plums.") {
                        start("m7", "Count the plums.")
                    } else if body.contains("4 pears.") {
                        complete("m6", "Pears: 4.")
                    } else if body.contains("call_m4") {
                        wait("m5")
                    } else if body.contains("Ask it about pears.") {
                        tool_call(
                            "m4",
                            crew::MESSAGE_AGENT,
                            serde_json::json!({"to": "r1", "message": "Count the pears too."}),
                        )
                    } else if body.contains("3 apples.") {
                        complete("m3", "Apples: 3.")
                    } else if body.contains("call_m1") {
                        wait("m2")
                    } else {
                        start("m1", "Count the apples.")
                    }
                })
            }
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        let arko = (harness.main_config.clone(), harness.worker_config.clone());
        // The agents as fin built them.
        for config in [&mut harness.main_config, &mut harness.worker_config] {
            config.name = config.name.replace("Arko", "fin");
            config.role_description = config.role_description.replace("Arko", "fin");
            config.instructions = config.instructions.replace("Arko", "fin");
        }
        assert!(
            harness
                .main_config
                .role_description
                .starts_with("You are fin,")
        );
        harness.open(false).unwrap();
        let end = harness
            .turn(Prompt::User("How many apples?".into()), &mut inputs)
            .await;
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Apples: 3.");
        harness.crew.as_ref().unwrap().shutdown().await;
        // fin named the workflow `fin`.
        let run = harness.session.run_dir();
        for entry in std::fs::read_dir(&run).unwrap() {
            let path = entry.unwrap().path();
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                let text = std::fs::read_to_string(&path).unwrap();
                let text = text
                    .replace(r#""workflow_name": "arko""#, r#""workflow_name": "fin""#)
                    .replace(r#""workflow_name":"arko""#, r#""workflow_name":"fin""#);
                std::fs::write(&path, text).unwrap();
            }
        }
        let checkpoint = harness.session.latest_checkpoint().unwrap();
        assert_eq!(saved_setup(&checkpoint, &run).unwrap().name, "fin");

        // Arko builds its agents as Arko, and resumes the session.
        (harness.main_config, harness.worker_config) = arko;
        harness.open(true).unwrap();
        harness.start_new_workers();
        assert!(harness.unoffered.is_none(), "{:?}", harness.unoffered);
        let end = harness
            .turn(Prompt::User("Ask it about pears.".into()), &mut inputs)
            .await;
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Pears: 4.");
        let end = harness
            .turn(Prompt::User("Count the plums.".into()), &mut inputs)
            .await;
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Plums: 2.");
        let bodies = bodies.lock().unwrap().clone();
        let resumed = bodies
            .iter()
            .rfind(|body| body.contains("2 plums.") && !body.contains("You are agent run"))
            .unwrap();
        assert!(
            resumed.contains("You are fin,"),
            "the main agent's saved instructions"
        );
        assert!(!resumed.contains("You are Arko"));
        let follow_up = bodies
            .iter()
            .find(|body| {
                body.contains("Count the pears too.") && body.contains("You are agent run r1")
            })
            .unwrap();
        assert!(
            follow_up.contains("3 apples."),
            "r1 continued its conversation"
        );
        assert!(
            bodies
                .iter()
                .any(|body| body.contains("You are agent run r2"))
        );
        harness.crew.as_ref().unwrap().shutdown().await;

        // It is still fin's workflow, so it resumes again.
        let checkpoint = harness.session.latest_checkpoint().unwrap();
        let saved = saved_setup(&checkpoint, &harness.session.run_dir()).unwrap();
        assert_eq!(saved.name, "fin");
        harness.open(true).unwrap();
        harness.crew.as_ref().unwrap().shutdown().await;
    }

    /// A session's saved setup holds each agent name's latest run's
    /// configuration, as the whole checkpoint gives it, and the task files
    /// of earlier runs are not read.
    #[test]
    fn the_saved_setup_is_that_of_each_agents_latest_run() {
        let temp = tempfile::tempdir().unwrap();
        let run = temp.path();
        let opus = ModelSettings {
            model: resolve_model("opus").unwrap().id,
            effort: Effort::High,
            fast: false,
            cache_1h: false,
            handover_at: None,
        };
        let settings = AgentSettings::for_test(&opus, &opus);
        let task = |agent: &str, instructions: &str| {
            let mut config = if agent == MAIN {
                agents::main_config(&settings).unwrap()
            } else {
                agents::worker_config(&settings).unwrap()
            };
            config.instructions = instructions.into();
            arko_agents::Task::new(config, "Go.".into(), run.into(), None)
        };
        // Runs of both agents, each with another configuration than the
        // run before it.
        let mut earlier = Vec::new();
        let mut records = Vec::new();
        for (n, (agent, instructions)) in [
            (MAIN, "main 1"),
            (WORKER, "worker 1"),
            (MAIN, "main 2"),
            (WORKER, "worker 2"),
            (WORKER, "worker 3"),
        ]
        .into_iter()
        .enumerate()
        {
            let task = task(agent, instructions);
            let file = format!("agents/{}/{n}.json", task.id);
            std::fs::create_dir_all(run.join(&file).parent().unwrap()).unwrap();
            std::fs::write(run.join(&file), serde_json::to_string(&task).unwrap()).unwrap();
            if instructions != "main 2" && instructions != "worker 3" {
                earlier.push(run.join(&file));
            }
            records.push(serde_json::json!({
                "agent_run_id": task.id,
                "agent_name": agent,
                "status": "Completed",
                "summary": "",
                "task_file": file,
            }));
        }
        // A checkpoint from before task files holds its results' tasks.
        let mut legacy = AgentResult::of_task("legacy".into(), task(WORKER, "legacy 1"));
        legacy.agent_run_id = uuid::Uuid::new_v4();
        legacy.status = AgentRunStatus::Completed;
        legacy.error = None;
        let checkpoint = run.join("checkpoint.json");
        std::fs::write(
            &checkpoint,
            serde_json::json!({
                "workflow_name": "fin",
                "checkpoint_id": uuid::Uuid::new_v4(),
                "timestamp": chrono::Utc::now(),
                "memory_snapshot": [],
                "message_queues": {},
                "budget_spent": 0.0,
                "agent_results": [legacy],
                "agent_runs": records,
            })
            .to_string(),
        )
        .unwrap();

        // What the whole checkpoint gives, meaning the last of each name's runs.
        let state: arko_workflows::persistence::state::WorkflowState =
            serde_json::from_str(&std::fs::read_to_string(&checkpoint).unwrap()).unwrap();
        let mut expected = std::collections::HashMap::new();
        for result in state.agent_results_in(run).unwrap() {
            expected.insert(
                result.agent_name.clone(),
                serde_json::to_value(&result.task().unwrap().agent_config).unwrap(),
            );
        }
        let configs = |saved: SavedSetup| {
            assert_eq!(saved.name, "fin");
            saved
                .configs
                .into_iter()
                .map(|(agent, config)| (agent, serde_json::to_value(config).unwrap()))
                .collect::<std::collections::HashMap<_, _>>()
        };
        assert_eq!(configs(saved_setup(&checkpoint, run).unwrap()), expected);
        let instructions = |agent: &str| expected[agent]["instructions"].as_str().unwrap();
        assert_eq!(instructions(MAIN), "main 2");
        assert_eq!(instructions(WORKER), "worker 3");
        assert_eq!(instructions("legacy"), "legacy 1");

        for file in earlier {
            std::fs::remove_file(file).unwrap();
        }
        assert_eq!(configs(saved_setup(&checkpoint, run).unwrap()), expected);

        // A checkpoint that describes its runs' tasks gives their
        // configurations without the task files.
        let mut described: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&checkpoint).unwrap()).unwrap();
        for record in described["agent_runs"].as_array_mut().unwrap() {
            let file = run.join(record["task_file"].as_str().unwrap());
            if let Ok(json) = std::fs::read_to_string(&file) {
                let task = serde_json::from_str(&json).unwrap();
                let info = AgentResult::of_task(String::new(), task).info().clone();
                record["info"] = serde_json::to_value(info).unwrap();
                std::fs::remove_file(file).unwrap();
            }
        }
        std::fs::write(&checkpoint, described.to_string()).unwrap();
        assert_eq!(configs(saved_setup(&checkpoint, run).unwrap()), expected);
    }

    fn request(questions: &str) -> UserInputRequest {
        UserInputRequest {
            workflow_run_id: uuid::Uuid::new_v4(),
            agent_run_id: uuid::Uuid::new_v4(),
            agent_name: MAIN.into(),
            questions: questions.into(),
            asked: Vec::new(),
            wait: true,
            context_arrived: arko_agents::ContextSignal::never(),
        }
    }

    /// The agent's questions reach the prompt, and the answer comes back, and
    /// without a terminal, the agent hears that no one can answer. The
    /// asker never fails the turn.
    #[tokio::test]
    async fn the_agents_questions_are_answered_at_the_prompt() {
        let alone = Asker {
            questions: None,
            feed: None,
            workflow: Default::default(),
            approvals: crate::approvals::Approvals::none(),
        };
        assert_eq!(alone.respond(request("Which?")).await.unwrap(), CANT_ASK);
        assert_eq!(
            alone.asked(request("Which?")).await.unwrap().as_deref(),
            Some(CANT_ASK)
        );

        let (sender, mut questions) = mpsc::unbounded_channel();
        let feed = remote::Feed::new(MAIN);
        let asker = Arc::new(Asker {
            questions: Some(sender),
            feed: Some(feed.clone()),
            workflow: Default::default(),
            approvals: crate::approvals::Approvals::none(),
        });
        let asking = tokio::spawn({
            let asker = asker.clone();
            async move { asker.respond(request("Tabs or spaces?")).await }
        });
        let question = questions.recv().await.unwrap();
        assert_eq!(question.text(), "Tabs or spaces?");
        assert!(question.plain(), "Arko's own question, without an id");
        let Some(crate::inputs::Answering::Text(answer)) = question.answer else {
            panic!("a wait for text");
        };
        answer.send("spaces".into()).unwrap();
        assert_eq!(asking.await.unwrap().unwrap(), "spaces");

        // Asked without waiting. The asker returns at once, and the answers
        // come later. The feed says which are open.
        let mut later = request("");
        later.wait = false;
        later.asked = vec![arko_agents::questions::AskedQuestion {
            id: "q1".into(),
            question: arko_agents::questions::Question {
                question: "Push now?".into(),
                ..Default::default()
            },
        }];
        // The main agent's questions are numbered for the session, one ask
        // at a time, and open as soon as its task records them, before the
        // asker's question reaches the screen.
        assert_eq!(asker.question_numbers(later.agent_run_id, MAIN, 2), Some(1));
        assert_eq!(asker.question_numbers(later.agent_run_id, MAIN, 1), Some(3));
        assert_eq!(asker.question_numbers(later.agent_run_id, WORKER, 1), None);
        asker.questions_recorded(later.agent_run_id, MAIN, &later.asked, false);
        assert_eq!(
            asker.open_questions(later.agent_run_id),
            Some(later.asked.clone())
        );
        assert_eq!(asker.asked(later.clone()).await.unwrap(), None);
        let question = questions.recv().await.unwrap();
        assert!(question.answer.is_none() && !question.plain());
        feed.ask(later.agent_run_id, &question.asked, false);
        assert_eq!(
            asker.open_questions(later.agent_run_id),
            Some(later.asked.clone())
        );

        let asking = tokio::spawn({
            let asker = asker.clone();
            async move { asker.respond(request("Still there?")).await }
        });
        drop(questions.recv().await.unwrap());
        assert_eq!(asking.await.unwrap().unwrap(), "(The user didn't answer.)");
        drop(questions);
        assert_eq!(asker.respond(request("Hello?")).await.unwrap(), CANT_ASK);
    }

    /// `Asker::respond` wakes directly on `UserInputRequest.context_arrived`
    /// for agent questions (without `Harness::wake_waits`), marks them unwaited
    /// on `feed` while keeping them open, leaves plain questions waiting for
    /// their direct answer, and still delivers a direct answer when given.
    #[tokio::test]
    async fn asker_respond_wakes_on_context_arrived_without_harness_wake_waits() {
        let (sender, mut questions) = mpsc::unbounded_channel();
        let feed = remote::Feed::new(MAIN);
        let asker = Arc::new(Asker {
            questions: Some(sender),
            feed: Some(feed.clone()),
            workflow: Default::default(),
            approvals: crate::approvals::Approvals::none(),
        });
        let run = uuid::Uuid::new_v4();
        let asked_q = |id: &str, text: &str| {
            vec![arko_agents::questions::AskedQuestion {
                id: id.into(),
                question: arko_agents::questions::Question {
                    question: text.into(),
                    ..Default::default()
                },
            }]
        };

        // Agent question woken by a note via context_arrived gets WAIT_MESSAGE.
        let source = arko_agents::ContextSource::new();
        let mut req = request("Tabs or spaces?");
        req.agent_run_id = run;
        req.asked = asked_q("q1", "Tabs or spaces?");
        req.context_arrived = source.call_signal();
        let asking = tokio::spawn({
            let asker = asker.clone();
            async move { asker.respond(req).await }
        });
        let q = questions.recv().await.unwrap();
        assert!(!q.plain());
        feed.ask(run, &q.asked, true);
        assert!(feed.open_questions_of(run)[0].waits);
        source.set_note_waits(true);
        source.notify();
        let reply = tokio::time::timeout(Duration::from_secs(5), asking)
            .await
            .expect("woke on note")
            .unwrap()
            .unwrap();
        assert_eq!(reply, crate::questions::WAIT_MESSAGE);
        let open = feed.open_questions_of(run);
        assert_eq!(open.len(), 1);
        assert!(open[0].state.is_open() && !open[0].waits, "{open:?}");

        // Agent question woken by a non-note update gets WAIT_UPDATE.
        let updates = arko_agents::ContextSource::new();
        let mut req = request("Push now?");
        req.agent_run_id = run;
        req.asked = asked_q("q2", "Push now?");
        req.context_arrived = updates.call_signal();
        let asking = tokio::spawn({
            let asker = asker.clone();
            async move { asker.respond(req).await }
        });
        let q = questions.recv().await.unwrap();
        feed.ask(run, &q.asked, true);
        updates.notify();
        let reply = tokio::time::timeout(Duration::from_secs(5), asking)
            .await
            .expect("woke on update")
            .unwrap()
            .unwrap();
        assert_eq!(reply, crate::questions::WAIT_UPDATE);
        let q2 = feed
            .open_questions_of(run)
            .into_iter()
            .find(|question| question.id == "q2")
            .unwrap();
        assert!(q2.state.is_open() && !q2.waits, "{q2:?}");

        // Direct answer on an agent question delivers the answer cleanly.
        let idle = arko_agents::ContextSource::new();
        let mut req = request("Keep logs?");
        req.agent_run_id = run;
        req.asked = asked_q("q3", "Keep logs?");
        req.context_arrived = idle.call_signal();
        let asking = tokio::spawn({
            let asker = asker.clone();
            async move { asker.respond(req).await }
        });
        let q = questions.recv().await.unwrap();
        assert!(
            q.answer
                .unwrap()
                .send(crate::questions::WAIT_ANSWERED.into())
        );
        assert_eq!(
            asking.await.unwrap().unwrap(),
            crate::questions::WAIT_ANSWERED
        );

        // Plain question (no agent id) does not wake on context_arrived.
        let plain_source = arko_agents::ContextSource::new();
        let mut req = request("Which file?");
        req.agent_run_id = run;
        req.context_arrived = plain_source.call_signal();
        let asking = tokio::spawn({
            let asker = asker.clone();
            async move { asker.respond(req).await }
        });
        let q = questions.recv().await.unwrap();
        assert!(q.plain());
        plain_source.set_note_waits(true);
        plain_source.notify();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !asking.is_finished(),
            "plain question does not wake on note"
        );
        assert!(q.answer.unwrap().send("main.rs".into()));
        assert_eq!(asking.await.unwrap().unwrap(), "main.rs");
    }

    /// Answering a question via `Harness` (which posts the answer note before
    /// sending `WAIT_ANSWERED`) never races with `Asker::respond`'s
    /// `context_arrived` wake, and concurrent wakes during `question_asked`
    /// never leave a question marked as waited for.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_answer_and_context_wake_never_race_or_leave_waits_stuck() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let run = uuid::Uuid::new_v4();
        harness.feed.questions_run(Some(run));

        // Racing Harness::reply_text against concurrent context_arrived wakes
        // across worker threads stays strictly consistent. If Harness wins the
        // claim (Replied::Answered), Asker returns WAIT_ANSWERED. If
        // context_arrived wins first (Replied::Noted), Asker returns
        // WAIT_MESSAGE. Neither side can disagree or stall.
        for i in 1..=200u32 {
            let id = format!("q{i}");
            let (sender, mut questions) = mpsc::unbounded_channel();
            let asker = Arc::new(Asker {
                questions: Some(sender),
                feed: Some(harness.feed.clone()),
                workflow: Default::default(),
                approvals: crate::approvals::Approvals::none(),
            });
            let source = arko_agents::ContextSource::new();
            let mut req = request("Tabs or spaces?");
            req.agent_run_id = run;
            req.asked = one_question(&id, "Tabs or spaces?");
            req.context_arrived = source.call_signal();
            let asking = tokio::spawn({
                let asker = asker.clone();
                async move { asker.respond(req).await }
            });
            let q = questions.recv().await.unwrap();
            harness.question_asked(q);
            let wake = tokio::spawn(async move {
                source.set_note_waits(true);
                source.notify();
            });
            let answer_reply = harness.reply_text("Spaces", std::slice::from_ref(&id));
            wake.await.unwrap();
            let got = tokio::time::timeout(Duration::from_secs(5), asking)
                .await
                .expect("wait finished")
                .unwrap()
                .unwrap();
            match answer_reply {
                crate::asking::Replied::Answered { .. } => {
                    assert_eq!(got, crate::questions::WAIT_ANSWERED, "iteration {i}");
                }
                crate::asking::Replied::Noted { .. } => {
                    assert_eq!(got, crate::questions::WAIT_MESSAGE, "iteration {i}");
                }
                other => panic!("iteration {i}: unexpected {other:?}"),
            }
        }

        // Concurrent context_arrived wakes racing with question_asked never
        // leave the question marked as waited for.
        for i in 201..=400u32 {
            let id = format!("q{i}");
            let (sender, mut questions) = mpsc::unbounded_channel();
            let asker = Arc::new(Asker {
                questions: Some(sender),
                feed: Some(harness.feed.clone()),
                workflow: Default::default(),
                approvals: crate::approvals::Approvals::none(),
            });
            let source = arko_agents::ContextSource::new();
            let mut req = request("Push now?");
            req.agent_run_id = run;
            req.asked = one_question(&id, "Push now?");
            req.context_arrived = source.call_signal();
            let asking = tokio::spawn({
                let asker = asker.clone();
                async move { asker.respond(req).await }
            });
            let q = questions.recv().await.unwrap();
            let wake = tokio::spawn(async move {
                source.set_note_waits(true);
                source.notify();
            });
            harness.question_asked(q);
            wake.await.unwrap();
            let got = tokio::time::timeout(Duration::from_secs(5), asking)
                .await
                .expect("wait woke")
                .unwrap()
                .unwrap();
            assert_eq!(got, crate::questions::WAIT_MESSAGE, "iteration {i}");
            let open = harness
                .feed
                .open_questions_of(run)
                .into_iter()
                .find(|question| question.id == id)
                .expect("question stays open");
            assert!(!open.waits, "iteration {i}: question stuck waiting");
        }
    }

    /// A session started before the search indexes, skills or the `mcp`
    /// tool were there is told that its agents don't get them. One saved
    /// with a tool for each MCP tool reaches the servers through those, so
    /// it isn't told of `mcp`.
    #[test]
    fn a_resumed_session_says_which_tools_its_agents_lack() {
        let opus = ModelSettings {
            model: resolve_model("opus").unwrap().id,
            effort: Effort::High,
            fast: false,
            cache_1h: false,
            handover_at: None,
        };
        let plain = AgentSettings::for_test(&opus, &opus);
        let saved_with = |change: &dyn Fn(&mut arko_agents::AgentConfig)| {
            let mut main = agents::main_config(&plain).unwrap();
            let mut worker = agents::worker_config(&plain).unwrap();
            change(&mut main);
            change(&mut worker);
            SavedSetup {
                name: WORKFLOW_NAME.into(),
                optional_tools: Default::default(),
                configs: [(MAIN.to_string(), main), (WORKER.to_string(), worker)].into(),
            }
        };
        let saved = saved_with(&|_| {});
        let fresh = |saved: &SavedSetup, settings: &AgentSettings| {
            let main = agents::main_config(settings).unwrap();
            let worker = agents::worker_config(settings).unwrap();
            unoffered(saved, &[(MAIN, &main), (WORKER, &worker)])
        };
        assert_eq!(fresh(&saved, &plain), None);
        // The tools it doesn't name are counted, one or many.
        let without = |names: &[&str]| {
            saved_with(&|config| {
                config
                    .tool_config
                    .available_tool_names
                    .retain(|name| !names.contains(&name.as_str()))
            })
        };
        let said = fresh(&without(&[shell::SHELL_TOOL_NAME]), &plain).unwrap();
        assert!(said.contains("started without 1 other tool, so"), "{said}");
        let said = fresh(
            &without(&[shell::SHELL_TOOL_NAME, "terminal_start"]),
            &plain,
        )
        .unwrap();
        assert!(said.contains("started without 2 other tools, so"), "{said}");
        let servers = ["github".to_string(), "db".to_string()];
        let folders = [PathBuf::from("/work/.claude/skills")];
        let with = AgentSettings {
            mcp_servers: &servers,
            skill_folders: &folders,
            index_tools: index::TOOL_NAMES,
            indexes: &[],
            ..AgentSettings::for_test(&opus, &opus)
        };
        assert_eq!(
            fresh(&saved, &with).unwrap(),
            "This session's saved conversations and workers started without the search index tools and skills, so they get them only from their next handover (those started after /model changed the model, or by /new continue, keep theirs). New conversations (/new) and new workers have them from the start."
        );
        // Saved before `mcp`, with a tool for each MCP tool, nothing is said
        // of it, and without, it is.
        let direct = saved_with(&|config| {
            let tools = &mut config.tool_config.available_tool_names;
            tools.retain(|name| name != "mcp");
            tools.push("mcp__github__create_issue".into());
        });
        let workers_too = AgentSettings {
            mcp_servers: &servers,
            mcp_for_workers: true,
            ..AgentSettings::for_test(&opus, &opus)
        };
        assert_eq!(fresh(&direct, &workers_too), None);
        let before = saved_with(&|config| {
            config
                .tool_config
                .available_tool_names
                .retain(|name| name != "mcp");
        });
        assert_eq!(
            fresh(&before, &plain).unwrap(),
            "This session's saved conversations and workers started without MCP servers (mcp), so they get them only from their next handover (those started after /model changed the model, or by /new continue, keep theirs). New conversations (/new) and new workers have them from the start."
        );
    }

    /// Tool modes change how a run reaches its tools. They aren't missing
    /// capabilities and don't belong in the resume notice.
    #[test]
    fn a_resume_notice_leaves_tool_modes_to_the_tools_command() {
        use crate::code_mode::Tools;
        let opus = ModelSettings {
            model: resolve_model("opus").unwrap().id,
            effort: Effort::High,
            fast: false,
            cache_1h: false,
            handover_at: None,
        };
        type Configs = (arko_agents::AgentConfig, arko_agents::AgentConfig);
        let setup = |tools| -> Configs {
            let settings = AgentSettings {
                tools,
                index_tools: index::TOOL_NAMES,
                indexes: &[],
                ..AgentSettings::for_test(&opus, &opus)
            };
            (
                agents::main_config(&settings).unwrap(),
                agents::worker_config(&settings).unwrap(),
            )
        };
        let saved = |(main, worker): Configs| SavedSetup {
            name: WORKFLOW_NAME.into(),
            optional_tools: Default::default(),
            configs: [(MAIN.to_string(), main), (WORKER.to_string(), worker)].into(),
        };
        let said = |was: Configs, now: Configs| {
            unoffered(&saved(was), &[(MAIN, &now.0), (WORKER, &now.1)])
        };
        for before in Tools::ALL {
            for after in Tools::ALL {
                assert_eq!(
                    said(setup(before), setup(after)),
                    None,
                    "{before:?} to {after:?}"
                );
            }
        }
    }

    /// `/context-window` raises a model's window on the ChatGPT login for
    /// every session. It keeps it in Arko's folder, and the session's client
    /// goes by it, as do the main agent's automatic handover size and the
    /// most `/handover-at` takes. A size the user set stays, and nothing is
    /// stored as one. A size past the most is held to it, and one under the
    /// default is refused.
    #[tokio::test]
    async fn the_context_window_moves_the_window_and_the_automatic_handover() {
        let temp = tempfile::tempdir().unwrap();
        let client = LLMClient::new().with_openai_chatgpt_oauth("access", None, "account");
        let (mut harness, _inputs, _sender) = harness(temp.path(), client, true);
        let way = harness.providers.openai_auth.clone();
        way.set(Some(providers::OpenAiAuth::ChatGpt));
        // The main agent's configuration holds its model's default.
        let mut main = harness.main_config.clone();
        let model = main.llm_config.model.clone();
        let (id, name) = (model.id.clone(), handover::worker_model_label(&model));
        main.handover = Some(arko_agents::HandoverConfig::at_input_tokens(
            agents::configured_handover(&model, way.get()),
        ));
        harness.handover.configure_for(&main, &way);
        let sizes = |harness: &Harness| (harness.handover.at(), harness.handover.most());
        assert_eq!(sizes(&harness), (222_800, 258_400));
        let said = |harness: &Harness| {
            let items = harness.feed.subscribe().0.items;
            items
                .last()
                .map(|item| item.text.clone())
                .unwrap_or_default()
        };
        let file = temp.path().join("arko").join("context-windows.json");

        harness.context_window_command("872k");
        let text = said(&harness);
        for line in [
            format!("{name}'s context window on the ChatGPT login is now 872k, for every session."),
            "The main agent now hands over at 762,800 tokens of input.".into(),
            "/handover-at takes up to 828,400 on it.".into(),
        ] {
            assert!(text.contains(&line), "{text}");
        }
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            format!("{{\n  \"{id}\": 872000\n}}\n")
        );
        assert_eq!(harness.client.max_input_tokens(&model).await, Some(872_000));
        assert_eq!(sizes(&harness), (762_800, 828_400));
        assert_eq!(harness.handover.threshold().get(), None);
        assert_eq!(harness.settings.main_handover_at, None);

        // A size set with /handover-at stays as it was.
        harness.set_handover_at(500_000);
        harness.context_window_command(&format!("{id} 600k"));
        assert_eq!(sizes(&harness), (500_000, 570_000));
        harness.context_window_command(&format!("{id} 2m"));
        let text = said(&harness);
        assert!(
            text.contains("is now 872k, the most it takes, for every session."),
            "{text}"
        );
        assert_eq!(sizes(&harness), (500_000, 828_400));
        harness.handover.threshold().set(None);
        harness.context_window_command(&format!("{id} default"));
        let text = said(&harness);
        assert!(text.contains("is back to its default, 272k"), "{text}");
        assert!(
            text.contains("The main agent now hands over at 222,800 tokens of input."),
            "{text}"
        );
        assert_eq!(sizes(&harness), (222_800, 258_400));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "{}\n");
        assert_eq!(harness.client.max_input_tokens(&model).await, Some(272_000));

        for (argument, refused) in [
            ("100k", "goes from 272k to 872k."),
            ("opus 500k", "isn't an OpenAI model"),
            ("gpt-5.5-2026-04-23 400k", "can't be raised"),
        ] {
            harness.context_window_command(argument);
            let text = said(&harness);
            assert!(text.contains(refused), "{argument}: {text}");
        }
        harness.context_window_command("");
        let text = said(&harness);
        assert!(
            text.contains(&format!(
                "{name}'s context window on the ChatGPT login is 272k, and goes up to 872k."
            )),
            "{text}"
        );
    }

    /// What `harness`'s agents are built from, meaning its settings, without MCP
    /// servers, skills or indexes.
    fn agent_settings_of(harness: &Harness) -> AgentSettings<'_> {
        let setup = providers::Setup::new(harness.settings.openai_auth);
        AgentSettings::for_session(&harness.settings, Box::leak(Box::new(setup)))
    }

    /// A harness in `temp` on the model server's client, with workers,
    /// with a terminal when `interactive`. Returns it, its inputs, and
    /// what sends the user's input.
    pub(crate) fn harness(
        temp: &Path,
        client: LLMClient,
        interactive: bool,
    ) -> (Harness, Inputs, mpsc::UnboundedSender<Input>) {
        harness_running(temp, client, interactive, NO_LIMIT)
    }

    /// [`harness`] with at most `max_running` workers running at once.
    fn harness_running(
        temp: &Path,
        client: LLMClient,
        interactive: bool,
        max_running: u32,
    ) -> (Harness, Inputs, mpsc::UnboundedSender<Input>) {
        let luna = ModelSettings {
            model: resolve_model("luna").unwrap().id,
            effort: Effort::High,
            fast: false,
            cache_1h: false,
            handover_at: None,
        };
        let workspace = temp.join("work");
        std::fs::create_dir_all(&workspace).unwrap();
        // The session reaches OpenAI models by API key when the client
        // reaches them. (A ChatGPT login's client counts as a key's here, and
        // a test of the login's plan sets the way.)
        let openai = providers::OpenAiWay::new(
            client
                .has_provider(&arko_ai::Provider::OpenAI)
                .then_some(providers::OpenAiAuth::ApiKey),
        )
        .with_windows(client.chatgpt_windows().clone());
        let settings = Settings {
            openai_auth: openai.get(),
            ..Settings::for_test(&workspace, &luna)
        };
        let setup = providers::Setup::new(openai.clone());
        let agent_settings = AgentSettings::for_session(&settings, &setup);
        let main_config = agents::main_config(&agent_settings).unwrap();
        let worker_config = agents::worker_config(&agent_settings).unwrap();
        let root = temp.join("arko");
        let session = Session::create(&root).unwrap();
        let client = Arc::new(client);
        let output = Arc::new(Output::new(None, true));
        let stats = Arc::new(Mutex::new(Stats::default()));
        let feed = remote::Feed::new(MAIN);
        let keys = keys::Keys::new(client.clone(), openai.clone(), None, Some(feed.clone()));
        let (questions_sender, questions) = mpsc::unbounded_channel();
        let asker = Arc::new(Asker {
            feed: Some(feed.clone()),
            workflow: Default::default(),
            questions: interactive.then_some(questions_sender),
            approvals: crate::approvals::Approvals::new(
                Some(feed.clone()),
                interactive,
                Some(output.clone()),
            ),
        });
        let (crew, woken) = Crew::new(crew::Setup {
            session_id: session.id.clone(),
            session_dir: session.dir.clone(),
            output: output.clone(),
            max_running,
            cache_1h: false,
            openai_auth: openai.clone(),
            cache_lifetime: arko_ai::prompt_cache::PromptCacheLifetime::Known(Duration::from_secs(
                300,
            )),
            feed: Some(feed.clone()),
            refuse: Some({
                let keys = keys.clone();
                Arc::new(move |model: &arko_ai::Model| keys.refusal(model))
            }),
            asker: Some(asker.clone()),
            root: Some(root.clone()),
            indexes: None,
        });
        let (input_sender, receiver) = mpsc::unbounded_channel();
        let (remote_actions, remote_input) = mpsc::unbounded_channel();
        let outside = Arc::new(outside::Outside::new(false, Vec::new(), workspace.clone()));
        let background = Arc::<shell::Background>::default();
        let handover = Arc::new(handover::Handover::new(
            Arc::default(),
            None,
            None,
            Default::default(),
            output.clone(),
            feed.clone(),
        ));
        let gauges = Arc::new(Gauges {
            models: Mutex::default(),
            conversations: Mutex::default(),
            workflow: Mutex::new(None),
            crew: Mutex::new(None),
            stats: stats.clone(),
            outside: outside.clone(),
            handover: handover.clone(),
            keys: keys.clone(),
            text_replies: Default::default(),
            tools: Default::default(),
            cc_compact: Default::default(),
            worker_models: Default::default(),
            billing: Default::default(),
            monitor_wakes: Default::default(),
            keep_warm: Default::default(),
            keep_warm_route: Default::default(),
            worker_depth: Default::default(),
            worker_retry_cap: Default::default(),
            message_copies: Default::default(),
            builtin_skills: Default::default(),
            skill_load: Default::default(),
            extensions: Default::default(),
            project: Default::default(),
            background: background.clone(),
            feed: Some(feed.clone()),
            page: Mutex::default(),
            pairing: Arc::new(remote::Pairing::open(&session.dir).with_feed(feed.clone())),
            changed: Default::default(),
            title: Default::default(),
            published: Default::default(),
        });
        let details = Arc::new(details::Details::new(
            session.id.clone(),
            session.dir.clone(),
            root.clone(),
            gauges.clone(),
            None,
            Vec::new(),
            mcp::Servers::default(),
            Vec::new(),
        ));
        let mut harness = Harness {
            ask_about_workers: false,
            input_source: Source::Terminal,
            app_name: "Arko in a terminal",
            shows_page_links: false,
            details,
            settings,
            providers: setup.clone(),
            kept: crate::kept_notes::KeptNotes::new(&session.dir),
            session,
            client,
            keys,
            main_config,
            worker_config,
            tools: Vec::new(),
            run_code: Arc::new(crate::code_mode::RunCodeTool::new(
                crate::code_mode::file_tool_definitions(),
            )),
            withheld: Vec::new(),
            tool_modes: SessionToolModes::default(),
            test_hooks: Vec::new(),
            root,
            mcp: Default::default(),
            skill_folders: Vec::new(),
            skill_load: Default::default(),
            indexes: None,
            unoffered: None,
            output,
            stats,
            workflow: None,
            printer: None,
            conversation: Conversation::New,
            conversations: Default::default(),
            project: Default::default(),
            unread: Vec::new(),
            switched: false,
            queue_lines: !interactive,
            exiting: false,
            reopen: false,
            edited: None,
            cut_back: None,
            cut_report: None,
            refresh_turn: false,
            only_workers: false,
            images: Default::default(),
            pending_images: Vec::new(),
            pending_refs: Vec::new(),
            crew: Some(crew),
            asker,
            one_shot: !interactive,
            naming: Default::default(),
            exit_warned: false,
            jobs_shown: Vec::new(),
            jobs_listed: Vec::new(),
            quit_popup: None,
            news_hint_shown: false,
            alert_hint_shown: false,
            feed,
            remote: None,
            remote_actions,
            remote_bind: None,
            gauges,
            outside,
            handover,
            background,
            interrupted_told: false,
            user_active_at: std::time::SystemTime::now(),
            waiting: Vec::new(),
            labelled: None,
            main_reconfigured: false,
            earlier: Arc::default(),
            continue_asked: None,
            notes_refused: false,
        };
        harness.open(false).unwrap();
        let inputs = Inputs {
            receiver,
            pending: None,
            questions,
            woken: Some(woken),
            remote: remote_input,
            requests: mpsc::unbounded_channel().1,
            finished: None,
            late: None,
            alerts: None,
            late_alert: None,
        };
        (harness, inputs, input_sender)
    }

    fn summary(harness: &Harness) -> String {
        match &harness.conversation {
            Conversation::Answered(result) => result.summary.clone(),
            _ => panic!("the conversation wasn't answered"),
        }
    }

    /// The lines of the turns Arko started, as a session that reopens shows
    /// them, read back from the conversation. Only the notices marked as
    /// opening a turn are in it.
    #[cfg(unix)]
    fn reopened_openings(harness: &Harness) -> Vec<String> {
        reopened_openings_beside(harness)
            .into_iter()
            .map(|(text, _)| text)
            .collect()
    }

    /// The lines of the turns Arko started in a reopened session's
    /// transcript, with what each says beside the workers' rows.
    fn reopened_openings_beside(harness: &Harness) -> Vec<(String, Option<String>)> {
        let Conversation::Answered(result) = &harness.conversation else {
            panic!("the conversation wasn't answered");
        };
        let task = result.task().unwrap();
        remote::history(
            &task.conversation.messages,
            task.agent_config.tool_config.ends_task_with_text(),
            &crate::images::Images::default(),
        )
        .into_iter()
        .filter(|item| item.kind == remote::Kind::Notice && item.opens_turn)
        .map(|item| (item.text, item.beside_rows))
        .collect()
    }

    /// The lines of the turns Arko started in the page's history, those
    /// its items mark as opening a turn.
    #[cfg(unix)]
    fn live_openings(feed: &remote::Feed) -> Vec<String> {
        live_openings_beside(feed)
            .into_iter()
            .map(|(text, _)| text)
            .collect()
    }

    /// The lines of the turns Arko started in the page's history, with what
    /// each says beside the workers' rows.
    fn live_openings_beside(feed: &remote::Feed) -> Vec<(String, Option<String>)> {
        feed.subscribe()
            .0
            .items
            .iter()
            .map(|item| serde_json::to_value(item).unwrap())
            .filter(|item| item["kind"] == "notice" && item["opens_turn"] == true)
            .map(|item| {
                (
                    item["text"].as_str().unwrap_or_default().to_string(),
                    item["beside_rows"].as_str().map(str::to_string),
                )
            })
            .collect()
    }

    /// The status is read without the cost ledger, which grows with every
    /// call. Run with --ignored --nocapture for the times, with 10,000
    /// entries, of a read and of what each read did before (the list price
    /// from a copy of the ledger).
    #[tokio::test]
    #[ignore]
    async fn reading_the_status_doesnt_walk_the_ledger() {
        let temp = tempfile::tempdir().unwrap();
        let (harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), false);
        let workflow = harness.workflow().clone();
        for n in 0..10_000 {
            workflow
                .context()
                .budget
                .add_manual_cost(0.0001, &format!("cost {n}"), None);
        }
        let reads = 200;
        let start = std::time::Instant::now();
        for _ in 0..reads {
            std::hint::black_box(remote::Meter::read(harness.gauges.as_ref()));
        }
        let read = start.elapsed() / reads;
        let start = std::time::Instant::now();
        for _ in 0..reads {
            std::hint::black_box(providers::api_price(&workflow.cost_ledger()));
        }
        let ledger = start.elapsed() / reads;
        println!(
            "10,000 ledger entries: a status read {read:?}; a copy of the ledger and its list price {ledger:?}"
        );
        assert!((remote::Meter::read(harness.gauges.as_ref()).cost - 1.0).abs() < 1e-6);
    }

    /// `/stop-workers WORKER` stops that one. A worker not running, or none
    /// by that name, is said.
    #[tokio::test]
    async fn one_worker_is_stopped_by_name() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        #[derive(Clone, Default)]
        struct Printed(Arc<Mutex<Vec<String>>>);
        impl ui::Printer for Printed {
            fn print(&mut self, text: String) -> Result<(), ()> {
                self.0
                    .lock()
                    .unwrap()
                    .extend(text.lines().map(str::to_string));
                Ok(())
            }
        }
        let hold = Arc::new(tokio::sync::Notify::new());
        let server = ModelServer::start(Arc::new({
            let hold = hold.clone();
            move |_, body: String| {
                let hold = hold.clone();
                Box::pin(async move {
                    if body.contains("You are agent run r1") {
                        hold.notified().await;
                        complete("w", "Counted.")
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
            }
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), false);
        let end = harness
            .turn(Prompt::User("How many files?".into()), &mut inputs)
            .await;
        assert!(matches!(end, TurnEnd::Answered));
        let crew = harness.crew.clone().unwrap();
        assert_eq!(crew.running(), ["r1"]);
        let printed = Printed::default();
        harness.output = Arc::new(Output::new(Some(Box::new(printed.clone())), false));
        let said = |command: &str, harness: &Harness| {
            harness.command(command);
            printed
                .0
                .lock()
                .unwrap()
                .last()
                .cloned()
                .unwrap_or_default()
        };
        assert_eq!(
            said("/stop-workers r9", &harness),
            "There is no worker r9. /workers lists them."
        );
        assert_eq!(
            said("/stop-workers r1", &harness),
            "Stopping r1. A message from the agent resumes it."
        );
        tokio::time::timeout(Duration::from_secs(10), async {
            while !crew.running().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(said("/stop-workers r1", &harness), "r1 isn't running.");
        assert_eq!(command("/stop-workers r1"), Some("/stop-workers r1"));
        crew.shutdown().await;
    }

    /// A mock model for a main agent that starts the worker r1 to count the
    /// files, and for r1, whose request reports `input` tokens.
    async fn worker_counting_server(input: usize) -> crate::mock_model::ModelServer {
        use crate::mock_model::{ModelServer, complete, tool_call, with_input};
        ModelServer::start(Arc::new(move |_, body: String| {
            Box::pin(async move {
                if body.contains("You are agent run r1") {
                    with_input(complete("w", "There are 3 files."), input)
                } else if body.contains("There are 3 files.") {
                    complete("m3", "Final: 3 files.")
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
        .await
    }

    /// The status gives what the main agent's model accepts from the start,
    /// and each worker's context, as its latest request reported it, with
    /// its handover size.
    #[tokio::test]
    async fn the_status_reports_the_models_room_and_each_workers_context() {
        let server = worker_counting_server(7_777).await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), false);
        let luna = resolve_model("luna").unwrap();
        let reading = remote::Meter::read(harness.gauges.as_ref());
        assert_eq!(reading.context_window, Some(luna.max_input_tokens));
        assert!(reading.agents.is_empty());
        let end = harness
            .turn(Prompt::User("How many files?".into()), &mut inputs)
            .await;
        assert!(matches!(end, TurnEnd::Answered));
        let end =
            tokio::time::timeout(Duration::from_secs(30), harness.finish_workers(&mut inputs))
                .await
                .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        // /workers, as data.
        let workers = harness.details.workers();
        assert_eq!(workers.len(), 1);
        assert_eq!(workers[0].id, "r1");
        assert_eq!(workers[0].task, "Count the files.");
        assert_eq!(workers[0].report.as_deref(), Some("There are 3 files."));
        let cost = harness.details.cost();
        assert!(
            cost.main.input > 0 && cost.workers.input >= 7_777,
            "{cost:?}"
        );
        let reading = remote::Meter::read(harness.gauges.as_ref());
        assert_eq!(reading.agents.len(), 1, "{:?}", reading.agents);
        let r1 = &reading.agents[0];
        assert_eq!(r1.id, "r1");
        assert_eq!(r1.context_tokens, Some(7_777));
        assert_eq!(r1.handover_at, Some(200_000), "luna's own size");
        assert!(!r1.compacts);
        harness.crew.as_ref().unwrap().shutdown().await;
    }

    /// A session whose main agent started the worker r1 on the mock model,
    /// which reported `input` tokens in its latest request and finished. Gives
    /// the status and the feed's snapshot a front end starts from.
    pub(crate) async fn session_with_a_worker_that_ran(
        input: usize,
    ) -> (remote::Reading, remote::Snapshot) {
        let server = worker_counting_server(input).await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), false);
        let end = harness
            .turn(Prompt::User("How many files?".into()), &mut inputs)
            .await;
        assert!(matches!(end, TurnEnd::Answered));
        let end =
            tokio::time::timeout(Duration::from_secs(30), harness.finish_workers(&mut inputs))
                .await
                .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        harness.flush_printer().await;
        let reading = remote::Meter::read(harness.gauges.as_ref());
        let (snapshot, _updates) = harness.feed.subscribe();
        harness.crew.as_ref().unwrap().shutdown().await;
        (reading, snapshot)
    }

    /// What /session, /mcp and /skills say is there as data too, as the
    /// session changes.
    #[tokio::test]
    async fn the_details_answer_as_data() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let session = harness.details.session();
        assert_eq!(session.id, harness.session.id);
        assert_eq!(session.workspace, harness.settings.workspace);
        assert_eq!(session.main.model, resolve_model("luna").unwrap().id);
        assert_eq!(
            session.main.shown,
            harness.settings.describe(&harness.settings.main)
        );
        assert_eq!(
            session.workers.as_ref().map(|workers| workers.max_running),
            Some(None)
        );
        assert!(!session.outside);
        assert!(harness.live_command("/outside on", Source::Terminal));
        assert!(
            harness.details.session().outside,
            "published by the command"
        );
        let mcp = harness.details.mcp();
        assert!(mcp.servers.is_empty());
        assert_eq!(mcp.user_file, temp.path().join("arko").join(mcp::USER_FILE));
        let skills = harness.details.skills().unwrap();
        assert!(skills.skills.is_empty());
        assert_eq!(skills.own_folder, temp.path().join("arko").join("skills"));
        assert!(harness.details.workers().is_empty());
        let cost = harness.details.cost();
        assert_eq!((cost.billed(), cost.embeddings), (0.0, None));
    }

    /// What a front end asks waits while Arko only waits for the workers
    /// (no terminal), and a switch between Chat and Agent or an export waits
    /// for what the user typed to reach the agent. Each says so.
    #[tokio::test]
    async fn requests_say_what_they_wait_for() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        harness.open(false).unwrap();
        harness.only_workers = true;
        let (reply, answer) = oneshot::channel();
        harness
            .request(crate::engine::Request::RefreshCache { reply }, false)
            .await;
        assert_eq!(
            answer.await.unwrap(),
            Err("Arko is only waiting for the workers now.".to_string())
        );
        // An export waits for anything that can still add to the
        // conversation, meaning the workers' news, input waiting to be read, or
        // what was typed during the last turn.
        async fn export(harness: &mut Harness, waiting: bool) -> Result<(), String> {
            let (reply, answer) = oneshot::channel();
            harness
                .request(
                    crate::engine::Request::ExportConversation { reply },
                    waiting,
                )
                .await;
            answer.await.unwrap().map(|_| ())
        }
        let after_the_reply = Err("Export after the reply finishes.".to_string());
        assert_eq!(export(&mut harness, false).await, after_the_reply);
        harness.only_workers = false;
        assert_eq!(export(&mut harness, true).await, after_the_reply);
        // With nothing to wait for, what the session saved is read (nothing
        // here).
        let read = export(&mut harness, false).await.unwrap_err();
        assert!(read.contains("session.json"), "{read}");
        harness.unread = vec!["also the tests".into()];
        let refused = export(&mut harness, false).await.unwrap_err();
        assert!(
            refused.contains("hasn't reached the agent yet"),
            "{refused}"
        );
        let (reply, answer) = oneshot::channel();
        harness
            .request(
                crate::engine::Request::SwitchMode {
                    to: Mode::Chat,
                    workspace: None,
                    reply,
                },
                false,
            )
            .await;
        let refused = answer.await.unwrap().unwrap_err();
        assert!(refused.contains("typed during the last turn"), "{refused}");
        assert_eq!(harness.settings.mode, Mode::Agent);
        if let Some(crew) = &harness.crew {
            crew.shutdown().await;
        }
    }

    /// A session is named by its first message's start until the user
    /// renames it (also during a turn), and an empty name goes back.
    #[tokio::test]
    async fn the_session_is_named_by_its_first_message_or_by_the_user() {
        use crate::mock_model::{ModelServer, complete};
        let server = ModelServer::start(Arc::new(move |_, _| {
            Box::pin(async move { complete("1", "Done.") })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), false);
        let title = |harness: &Harness| remote::Meter::read(harness.gauges.as_ref()).title;
        let end = harness
            .turn(
                Prompt::User("Count the pears in the basket.".into()),
                &mut inputs,
            )
            .await;
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(title(&harness), "Count the pears in the basket.");
        assert_eq!(
            harness.session.load_settings().unwrap().title.as_deref(),
            Some("Count the pears in the basket.")
        );
        async fn rename(harness: &mut Harness, name: &str) -> Result<(), String> {
            let (reply, answer) = oneshot::channel();
            harness
                .request(
                    crate::engine::Request::Rename {
                        title: name.into(),
                        reply,
                    },
                    false,
                )
                .await;
            answer.await.unwrap()
        }
        assert_eq!(rename(&mut harness, "Pears").await, Ok(()));
        assert_eq!(title(&harness), "Pears");
        assert_eq!(rename(&mut harness, "").await, Ok(()));
        assert_eq!(title(&harness), "Count the pears in the basket.");
        harness.crew.as_ref().unwrap().shutdown().await;
    }

    /// `/new` and `/resume N` mark where the conversation changes in the
    /// feed. A client showing one conversation at a time starts after the
    /// mark, one keeping them all draws it as a separator.
    #[tokio::test]
    async fn new_and_resume_put_a_separator_in_the_feed() {
        use crate::mock_model::{ModelServer, complete};
        let server = ModelServer::start(Arc::new(move |_, _| {
            Box::pin(async move { complete("1", "Done.") })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        let turn = |text: &str| Prompt::User(text.into());
        let end = harness.turn(turn("Count the pears."), &mut inputs).await;
        assert!(matches!(end, TurnEnd::Answered));
        harness.new_conversation();
        let end = harness.turn(turn("Count the apples."), &mut inputs).await;
        assert!(matches!(end, TurnEnd::Answered));
        harness.resume_command("1").await;
        let marks: Vec<String> = harness
            .feed
            .subscribe()
            .0
            .items
            .into_iter()
            .filter(|item| item.kind == remote::Kind::Conversation)
            .map(|item| item.text)
            .collect();
        assert_eq!(
            marks,
            ["New conversation", "Conversation 1 · Count the pears."]
        );
        harness.crew.as_ref().unwrap().shutdown().await;
    }

    /// A resumed conversation's size is in the status before its next
    /// request says it.
    #[tokio::test]
    async fn a_resumed_conversation_reports_its_size_at_once() {
        use crate::mock_model::{ModelServer, complete, with_input};
        let server = ModelServer::start(Arc::new(move |_, _| {
            Box::pin(async move { with_input(complete("1", "Done."), 4_242) })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), false);
        let end = harness
            .turn(Prompt::User("Do it.".into()), &mut inputs)
            .await;
        assert!(matches!(end, TurnEnd::Answered));
        // As a new Arko resumes it.
        lock(&harness.stats).context_tokens = None;
        harness.open(true).unwrap();
        let reading = remote::Meter::read(harness.gauges.as_ref());
        assert_eq!(reading.context_tokens, Some(4_242));
        harness.crew.as_ref().unwrap().shutdown().await;
    }

    /// With -p, the agent starts a worker and replies. Arko waits for the
    /// worker, and its report starts a turn whose reply is the answer.
    #[tokio::test]
    async fn a_one_shot_turn_waits_for_its_workers_and_hears_their_news() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = bodies.clone();
        let release = Arc::new(tokio::sync::Notify::new());
        let hold = release.clone();
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            seen.lock().unwrap().push(body.clone());
            let hold = hold.clone();
            Box::pin(async move {
                if body.contains("You are agent run r1") {
                    hold.notified().await;
                    complete("w", "There are 3 files.")
                } else if body.contains("There are 3 files.") {
                    complete("m3", "Final: 3 files.")
                } else if body.contains("Started r1") {
                    complete("m2", "r1 is counting; its report follows.")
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
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), false);
        let end = harness
            .turn(Prompt::User("How many files?".into()), &mut inputs)
            .await;
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "r1 is counting; its report follows.");
        let crew = harness.crew.clone().unwrap();
        assert_eq!(crew.running(), ["r1"]);
        assert!(harness.news_coming());

        // An app asks before quitting with a worker running.
        let (popup, mut asks) = mpsc::unbounded_channel();
        harness.quit_popup = Some(popup);
        harness.ask_about_workers = true;
        assert!(!harness.may_exit(Some(Vec::new())));
        let asked = asks.try_recv().unwrap();
        assert_eq!(
            (asked.jobs.len(), asked.workers),
            (0, vec![("r1".to_string(), None)])
        );
        harness.quit_popup = None;

        release.notify_one();
        let end =
            tokio::time::timeout(Duration::from_secs(30), harness.finish_workers(&mut inputs))
                .await
                .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Final: 3 files.");
        assert!(!harness.news_coming());
        let bodies = bodies.lock().unwrap().clone();
        let news = bodies
            .iter()
            .find(|body| body.contains("There are 3 files.") && !body.contains("You are agent run"))
            .unwrap();
        assert!(
            news.contains(&crate::openings::Opening::News.text()),
            "{news}"
        );
        // The turn's line says who reported, live and in the transcript a
        // reopened session reads from the conversation. Live, r1's report
        // is a row of its own too, so the line says nothing beside it for
        // the terminal and the page, which draw that row. A reopened session
        // has no such row.
        assert!(has(&harness.feed, "notice", "r1 reported", ""));
        assert_eq!(
            live_openings_beside(&harness.feed),
            [("r1 reported".to_string(), Some(String::new()))]
        );
        assert_eq!(
            reopened_openings_beside(&harness),
            [("r1 reported".to_string(), None)]
        );
        crew.shutdown().await;
    }

    /// A worker's message to the idle agent starts a turn whose line says
    /// who sent it, and its report starts the next, in the live transcript
    /// and in a reopened session's. Live, the worker's rows say it too.
    #[tokio::test]
    async fn the_line_of_a_turn_for_a_workers_message_names_the_worker() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            Box::pin(async move {
                if body.contains("You are agent run r1") {
                    if body.contains("Use the blue branch.") {
                        complete("w3", "Blue branch checked.")
                    } else if body.contains("Sent. Your lead") {
                        tool_call(
                            "w2",
                            crew::WAIT_FOR_AGENTS,
                            serde_json::json!({"timeout_seconds": 10}),
                        )
                    } else {
                        tool_call(
                            "w1",
                            crew::MESSAGE_AGENT,
                            serde_json::json!({"to": "lead", "message": "Which branch should I check?"}),
                        )
                    }
                } else if body.contains("Blue branch checked.") {
                    complete("m5", "The blue branch is checked.")
                } else if body.contains("Which branch should I check?") {
                    if body.contains("Sent.") {
                        complete("m4", "I told r1 to use blue.")
                    } else {
                        tool_call(
                            "m3",
                            crew::MESSAGE_AGENT,
                            serde_json::json!({"to": "r1", "message": "Use the blue branch."}),
                        )
                    }
                } else if body.contains("Started r1") {
                    complete("m2", "r1 is on it.")
                } else {
                    tool_call(
                        "m1",
                        crew::START_AGENT,
                        serde_json::json!({"agent": WORKER, "task": "Check a branch after asking which one."}),
                    )
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), false);
        let end = harness
            .turn(Prompt::User("Check a branch.".into()), &mut inputs)
            .await;
        assert!(matches!(end, TurnEnd::Answered));
        let end =
            tokio::time::timeout(Duration::from_secs(30), harness.finish_workers(&mut inputs))
                .await
                .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "The blue branch is checked.");
        // Each turn's line names the worker, live and reopened. Live, its
        // message and its report are rows of their own too, so the lines
        // say nothing beside them for the terminal and the page.
        let lines = ["r1 messaged the lead", "r1 reported"];
        for line in lines {
            assert!(has(&harness.feed, "notice", line, ""), "{line}");
        }
        let beside = |rest: Option<String>| lines.map(|line| (line.to_string(), rest.clone()));
        assert_eq!(
            live_openings_beside(&harness.feed),
            beside(Some(String::new()))
        );
        assert_eq!(reopened_openings_beside(&harness), beside(None));
        harness.crew.as_ref().unwrap().shutdown().await;
    }

    /// The message of a turn started for news that goes out again says part of
    /// it reached the agent before but not whole. Other news opens as before.
    #[tokio::test]
    async fn the_message_of_resent_news_says_so() {
        use crate::mock_model::{ModelServer, complete};
        use crate::openings::Opening;
        let server =
            ModelServer::start(Arc::new(|_, _| Box::pin(async { complete("m", "Done.") }))).await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), server.client(), false);
        let (fresh, _) = harness.compose(Prompt::News { resent: false });
        assert!(fresh.contains(&Opening::News.text()), "{fresh}");
        let (again, _) = harness.compose(Prompt::News { resent: true });
        assert!(again.contains(&Opening::ResentNews.text()), "{again}");
        assert!(!again.contains(&Opening::News.text()), "{again}");
    }

    /// Both directions share arko's mailbox, and a wait returns the report whole.
    #[tokio::test]
    async fn workers_and_lead_exchange_messages_and_reports_mid_turn() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let server = ModelServer::start(Arc::new(move |_, body: String| Box::pin(async move {
            if body.contains("You are agent run r1") {
                if body.contains("Use the blue branch.") { complete("w3", "Blue branch checked.") }
                else if body.contains("Sent. Your lead") {
                    tool_call("w2", crew::WAIT_FOR_AGENTS, serde_json::json!({"timeout_seconds": 10}))
                } else { tool_call("w1", crew::MESSAGE_AGENT, serde_json::json!({"to":"lead", "message":"Which branch should I check?"})) }
            } else if body.contains("Blue branch checked.") { complete("m5", "The blue branch is checked.") }
            else if body.contains("Use the blue branch.") { tool_call("m4", crew::WAIT_FOR_AGENTS, serde_json::json!({"runs":["r1"],"all":true,"timeout_seconds":10})) }
            else if body.contains("Which branch should I check?") { tool_call("m3", crew::MESSAGE_AGENT, serde_json::json!({"to":"r1", "message":"Use the blue branch."})) }
            else if body.contains("Started r1") { tool_call("m2", crew::WAIT_FOR_AGENTS, serde_json::json!({"timeout_seconds":10})) }
            else { tool_call("m1", crew::START_AGENT, serde_json::json!({"agent":WORKER,"task":"Check a branch after asking which one."})) }
        }))).await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Check it.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "The blue branch is checked.");
        harness.flush_printer().await;
        assert!(has(
            &harness.feed,
            "call",
            "message main “Which branch should I check?”",
            ""
        ));
        // The worker's own transcript, its place in the lead's, and its
        // summary.
        let (snapshot, _) = harness.feed.subscribe();
        assert!(
            snapshot
                .items
                .iter()
                .any(|item| item.kind == remote::Kind::WorkerLine
                    && item.agent == remote::MAIN_AGENT
                    && item.worker.as_deref() == Some("r1"))
        );
        assert!(snapshot.items.iter().any(|item| item.agent == "r1"
            && item.kind == remote::Kind::Reply
            && item.text == "Blue branch checked."));
        // The call that started it names it, which the quiet view needs to
        // leave the call out.
        assert!(
            snapshot
                .items
                .iter()
                .any(|item| item.kind == remote::Kind::Call
                    && item.agent == remote::MAIN_AGENT
                    && item.started.as_deref() == Some("r1"))
        );
        let r1 = &snapshot.workers[0];
        assert_eq!(r1.id, "r1");
        assert_eq!(r1.title, "Check a branch after asking which one.");
        assert_eq!(r1.state, remote::WorkerState::Finished);
        assert_eq!(r1.tool_calls, 2);
        let ledger = harness.workflow().context().budget.total_spent();
        assert!(harness.workflow().cost_ledger().entries.iter().any(|entry| {
            matches!(&entry.source, CostSource::Agent { agent_name, .. } if agent_name == WORKER)
                && entry.amount > 0.0
        }));
        assert_eq!(harness.spent(), ledger);
        let reading = remote::Meter::read(harness.gauges.as_ref());
        assert_eq!(reading.cost, ledger);
        assert_eq!(reading.api_price, None, "nothing ran on a plan");
        harness.crew.as_ref().unwrap().shutdown().await;
    }

    /// The feed reads from the workflow's own results which worker a call
    /// set going, for a start that queues its worker and for a message that
    /// continues a worker that finished.
    #[tokio::test]
    async fn the_calls_that_set_a_worker_going_name_it() {
        use crate::mock_model::{ModelServer, complete, tool_call, tool_calls};
        use std::sync::atomic::{AtomicBool, Ordering};
        let queued = Arc::new(AtomicBool::new(false));
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            let queued = queued.clone();
            Box::pin(async move {
                let start = |task: &str| {
                    (
                        crew::START_AGENT,
                        serde_json::json!({"agent": WORKER, "task": task}),
                    )
                };
                if body.contains("You are agent run r1") && body.contains("Once more.") {
                    complete("w3", "Done again.")
                } else if body.contains("You are agent run r1") {
                    // r1 runs until both starts have their results.
                    while !queued.load(Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    complete("w1", "First done.")
                } else if body.contains("You are agent run r2") {
                    complete("w2", "Second done.")
                } else if body.contains("call_m3") {
                    complete("m4", "Done.")
                } else if body.contains("call_m2") {
                    tool_call(
                        "m3",
                        crew::MESSAGE_AGENT,
                        serde_json::json!({"to": "r1", "message": "Once more."}),
                    )
                } else if body.contains("call_m1_1") {
                    queued.store(true, Ordering::SeqCst);
                    tool_call(
                        "m2",
                        crew::WAIT_FOR_AGENTS,
                        serde_json::json!({"runs": ["r1", "r2"], "all": true, "timeout_seconds": 10}),
                    )
                } else {
                    tool_calls("m1", &[start("First."), start("Second.")])
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) =
            harness_running(temp.path(), server.client(), true, 1);
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Do both.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Done.");
        harness.flush_printer().await;
        let (snapshot, _) = harness.feed.subscribe();
        let calls_of = |tool: &str| -> Vec<&remote::Item> {
            snapshot
                .items
                .iter()
                .filter(|item| item.kind == remote::Kind::Call)
                .filter(|item| item.tool.as_deref() == Some(tool))
                .collect()
        };
        let set = |tool: &str| -> Vec<Option<String>> {
            calls_of(tool)
                .iter()
                .map(|item| item.sets.clone())
                .collect()
        };
        let calls: Vec<_> = snapshot
            .items
            .iter()
            .filter(|item| item.kind == remote::Kind::Call)
            .map(|item| (&item.text, &item.outcome))
            .collect();
        assert_eq!(
            set(crew::START_AGENT),
            [Some("r1".to_string()), Some("r2".to_string())],
            "{calls:?}"
        );
        // (r2 waited for a place.)
        let started: Vec<_> = calls_of(crew::START_AGENT)
            .iter()
            .map(|item| item.started.clone())
            .collect();
        assert_eq!(started, [Some("r1".to_string()), None], "{calls:?}");
        assert_eq!(
            set(crew::MESSAGE_AGENT),
            [Some("r1".to_string())],
            "{calls:?}"
        );
        harness.crew.as_ref().unwrap().shutdown().await;
    }

    /// A wait that names no runs says it waits for the agent's workers,
    /// whatever runs are going, so it says the same once restored.
    #[tokio::test]
    async fn a_wait_says_what_it_waits_for() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            Box::pin(async move {
                let wait = |step| {
                    tool_call(
                        step,
                        crew::WAIT_FOR_AGENTS,
                        serde_json::json!({"timeout_seconds": 1}),
                    )
                };
                let start = |step| {
                    tool_call(
                        step,
                        crew::START_AGENT,
                        serde_json::json!({"agent": WORKER, "task": "Hold on."}),
                    )
                };
                if body.contains("You are agent run r1") && !body.contains("call_w1") {
                    tool_call(
                        "w1",
                        crew::WAIT_FOR_AGENTS,
                        serde_json::json!({"timeout_seconds": 1}),
                    )
                } else if body.contains("You are agent run") {
                    std::future::pending::<String>().await
                } else if body.contains("call_m9") {
                    complete("m10", "Done.")
                } else if body.contains("call_m8") {
                    wait("m9")
                } else if body.contains("call_m7") {
                    start("m8")
                } else if body.contains("call_m6") {
                    start("m7")
                } else if body.contains("call_m5") {
                    wait("m6")
                } else if body.contains("call_m4") {
                    start("m5")
                } else if body.contains("call_m3") {
                    start("m4")
                } else if body.contains("call_m2") {
                    wait("m3")
                } else if body.contains("call_m1") {
                    start("m2")
                } else {
                    wait("m1")
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        let end = tokio::time::timeout(
            Duration::from_secs(60),
            harness.turn(Prompt::User("Wait for things.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        harness.flush_printer().await;
        let (snapshot, _) = harness.feed.subscribe();
        let waits = |agent: &str| -> Vec<String> {
            snapshot
                .items
                .iter()
                .filter(|item| {
                    item.kind == remote::Kind::Call
                        && item.agent == agent
                        && item.text.starts_with("waiting for")
                })
                .map(|item| item.text.clone())
                .collect()
        };
        // A wait that names no runs waits for the agent's workers, the same
        // live and once restored.
        assert_eq!(waits(MAIN), ["waiting for workers"; 4]);
        // The agent list shows what the worker does.
        assert_eq!(waits("r1"), ["waiting for workers"]);
        let r1 = snapshot
            .workers
            .iter()
            .find(|worker| worker.id == "r1")
            .unwrap();
        assert_eq!(r1.last.as_deref(), Some("waiting for workers"));
        harness.crew.as_ref().unwrap().shutdown().await;
    }

    /// Ctrl-C preserves the worker and the workflow, and /new transfers its ownership.
    #[tokio::test]
    async fn a_lead_stop_and_new_conversation_keep_workers_alive() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let worker_release = Arc::new(tokio::sync::Notify::new());
        let lead_waiting = Arc::new(tokio::sync::Notify::new());
        let hold = worker_release.clone();
        let ready = lead_waiting.clone();
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            let hold = hold.clone();
            let ready = ready.clone();
            Box::pin(async move {
                if body.contains("You are agent run r1") {
                    hold.notified().await;
                    complete("w", "Worker survived.")
                } else if body.contains("Worker survived.") {
                    complete("m4", "Received the surviving worker's report.")
                } else if body.contains("Fresh lead") {
                    if body.contains("agent `worker`") {
                        complete("m3", "I own r1 now.")
                    } else {
                        tool_call("m2", crew::LIST_AGENTS, serde_json::json!({}))
                    }
                } else if body.contains("Started r1") {
                    ready.notify_one();
                    std::future::pending::<String>().await
                } else {
                    tool_call(
                        "m1",
                        crew::START_AGENT,
                        serde_json::json!({"agent":WORKER,"task":"Stay running."}),
                    )
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), true);
        let workflow = harness.workflow().clone();
        let interrupt = tokio::spawn(async move {
            lead_waiting.notified().await;
            sender.send(Input::Interrupt).unwrap();
            sender
        });
        let end = tokio::time::timeout(
            Duration::from_secs(25),
            harness.turn(Prompt::User("Start background work.".into()), &mut inputs),
        )
        .await
        .unwrap();
        let _sender = interrupt.await.unwrap();
        assert!(matches!(end, TurnEnd::Stopped));
        assert!(Arc::ptr_eq(&workflow, harness.workflow()));
        assert_eq!(harness.crew.as_ref().unwrap().running(), ["r1"]);
        let previous = workflow.subagents()[0].caller_run_id;
        harness.conversation = Conversation::New;
        let end = tokio::time::timeout(
            Duration::from_secs(15),
            harness.turn(Prompt::User("Fresh lead".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "I own r1 now.");
        let current = match &harness.conversation {
            Conversation::Answered(result) => result.agent_run_id,
            _ => unreachable!(),
        };
        assert_ne!(previous, current);
        assert_eq!(workflow.subagents()[0].caller_run_id, current);
        worker_release.notify_one();
        let end =
            tokio::time::timeout(Duration::from_secs(20), harness.finish_workers(&mut inputs))
                .await
                .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Received the surviving worker's report.");
        harness.crew.as_ref().unwrap().shutdown().await;
    }

    /// The feed's notices about stopping the turn, in order.
    fn stop_notices(harness: &Harness) -> Vec<String> {
        harness
            .feed
            .subscribe()
            .0
            .items
            .into_iter()
            .filter(|item| item.kind == remote::Kind::Notice && item.text.contains("Stopp"))
            .map(|item| item.text)
            .collect()
    }

    /// Ctrl-C read before the main agent's run started stops the run once
    /// it has, and the turn shows one line, that it stopped.
    #[tokio::test]
    async fn a_stop_before_the_run_starts_stops_it_once_it_does() {
        use crate::mock_model::ModelServer;
        // The model never answers, so only the stop ends the turn.
        let server =
            ModelServer::start(Arc::new(|_, _| Box::pin(std::future::pending::<String>()))).await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), true);
        // Typed before the turn reads anything. On this runtime's one
        // thread, the run the turn spawns hasn't started when it's read.
        sender.send(Input::Interrupt).unwrap();
        let end = tokio::time::timeout(
            Duration::from_secs(10),
            harness.turn(Prompt::User("Hello.".into()), &mut inputs),
        )
        .await
        .expect("the turn went on after the stop");
        assert!(matches!(end, TurnEnd::Stopped));
        assert!(!harness.feed.turn_is_stopping());
        assert_eq!(stop_notices(&harness), ["Stopped the turn."]);
    }

    /// Ctrl-C, then Ctrl-D while the turn stops, shows one line about the
    /// stop, which says the turn stopped.
    #[tokio::test]
    async fn quitting_while_the_turn_stops_says_it_stopped_once() {
        use crate::mock_model::ModelServer;
        let asked = Arc::new(tokio::sync::Notify::new());
        let ready = asked.clone();
        let server = ModelServer::start(Arc::new(move |_, _| {
            let ready = ready.clone();
            Box::pin(async move {
                ready.notify_one();
                std::future::pending::<String>().await
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), true);
        let keys = tokio::spawn(async move {
            asked.notified().await;
            sender.send(Input::Interrupt).unwrap();
            sender.send(Input::Eof).unwrap();
            sender
        });
        let end = tokio::time::timeout(
            Duration::from_secs(10),
            harness.turn(Prompt::User("Hello.".into()), &mut inputs),
        )
        .await
        .expect("the turn stopped");
        let _sender = keys.await.unwrap();
        assert!(matches!(end, TurnEnd::Exit));
        assert_eq!(stop_notices(&harness), ["Stopped the turn."]);
    }

    #[tokio::test]
    async fn resuming_a_session_restarts_its_interrupted_native_workers() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let workers = Arc::new(AtomicUsize::new(0));
        let seen = workers.clone();
        let started = Arc::new(tokio::sync::Notify::new());
        let ready = started.clone();
        let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
        let kept = bodies.clone();
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            let seen = seen.clone();
            let ready = ready.clone();
            kept.lock().unwrap().push(body.clone());
            Box::pin(async move {
                if body.contains("You are agent run r1") {
                    if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                        ready.notify_one();
                        std::future::pending::<String>().await
                    } else {
                        complete("w2", "Recovered the worker.")
                    }
                } else if body.contains("Recovered the worker.") {
                    complete("m3", "Worker recovery finished.")
                } else if body.contains("Started r1") {
                    complete("m2", "Worker is running.")
                } else {
                    tool_call(
                        "m1",
                        crew::START_AGENT,
                        serde_json::json!({"agent":WORKER,"task":"Resume this work."}),
                    )
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        assert!(matches!(
            harness
                .turn(Prompt::User("Start it.".into()), &mut inputs)
                .await,
            TurnEnd::Answered
        ));
        tokio::time::timeout(Duration::from_secs(10), started.notified())
            .await
            .unwrap();
        harness.crew.as_ref().unwrap().shutdown().await;
        harness.open(true).unwrap();
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(25), harness.finish_workers(&mut inputs))
                .await
                .unwrap(),
            TurnEnd::Answered
        ));
        assert_eq!(summary(&harness), "Worker recovery finished.");
        assert_eq!(workers.load(Ordering::SeqCst), 2);
        // The lead isn't told that r1 stopped as Arko closed, and it goes on.
        let told = bodies.lock().unwrap().clone();
        assert!(
            told.iter()
                .filter(|body| !body.contains("You are agent run r1"))
                .all(|body| !body.contains("stopped before it finished")),
            "{told:#?}"
        );
        harness.crew.as_ref().unwrap().shutdown().await;
    }

    /// Closing Arko stops a worker that still runs, without waiting out the
    /// 12 s that shutdown allows, and saves it as stopped.
    #[tokio::test]
    async fn closing_arko_stops_a_worker_that_is_blocked() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let started = Arc::new(tokio::sync::Notify::new());
        let ready = started.clone();
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            let ready = ready.clone();
            Box::pin(async move {
                if body.contains("You are agent run r1") {
                    ready.notify_one();
                    std::future::pending::<String>().await
                } else if body.contains("Started r1") {
                    complete("m2", "Worker is running.")
                } else {
                    tool_call(
                        "m1",
                        crew::START_AGENT,
                        serde_json::json!({"agent":WORKER,"task":"Block."}),
                    )
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        assert!(matches!(
            harness
                .turn(Prompt::User("Start it.".into()), &mut inputs)
                .await,
            TurnEnd::Answered
        ));
        tokio::time::timeout(Duration::from_secs(10), started.notified())
            .await
            .unwrap();
        let closing = Instant::now();
        harness.crew.as_ref().unwrap().shutdown().await;
        // The stop ends the worker's run at once. Without it, shutdown
        // waits its whole 12 s for a worker that never ends.
        assert!(
            closing.elapsed() < Duration::from_secs(6),
            "closing took {:?}",
            closing.elapsed()
        );
        let run = harness.session.dir.join("run");
        let latest = std::fs::read_to_string(run.join("latest-checkpoint")).unwrap();
        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(run.join(latest.trim())).unwrap())
                .unwrap();
        let workers = saved["subagents"]["runs"].as_array().unwrap();
        assert_eq!(workers.len(), 1, "{saved}");
        assert_eq!(workers[0]["state"], "stopped", "{saved}");
    }

    #[tokio::test]
    async fn legacy_sessions_explain_retired_tools_and_keep_their_archives() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            Box::pin(async move {
                // The stub's successful result allows ordinary completion after an obsolete call.
                if body.contains("This session uses the old worker tools.")
                    && body.contains("call_old")
                {
                    complete("done", "A new Arko session is needed for native workers.")
                } else if body.contains("Try the old tool") {
                    tool_call(
                        "old",
                        "start_worker",
                        serde_json::json!({"task":"Archived work"}),
                    )
                } else {
                    complete("saved", "Saved with old tools.")
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        harness
            .main_config
            .tool_config
            .available_tool_names
            .retain(|name| !crew::LEAD_TOOL_NAMES.contains(&name.as_str()));
        harness
            .main_config
            .tool_config
            .available_tool_names
            .push("start_worker".into());
        harness
            .tools
            .push(Arc::new(crew::LegacyTool("start_worker")));
        harness.crew = None;
        harness.open(false).unwrap();
        assert!(matches!(
            harness
                .turn(Prompt::User("Save it.".into()), &mut inputs)
                .await,
            TurnEnd::Answered
        ));
        let archive = harness.session.dir.join("workers");
        std::fs::create_dir_all(&archive).unwrap();
        std::fs::write(archive.join("workers.json"), "old workers").unwrap();
        harness.tools.clear();
        harness.open(true).unwrap();
        assert!(harness.crew.is_none());
        assert!(
            harness
                .unoffered
                .as_ref()
                .unwrap()
                .contains("/new resets this conversation but keeps its old tools")
        );
        assert!(matches!(
            tokio::time::timeout(
                Duration::from_secs(15),
                harness.turn(Prompt::User("Try the old tool".into()), &mut inputs)
            )
            .await
            .unwrap(),
            TurnEnd::Answered
        ));
        assert_eq!(
            std::fs::read_to_string(archive.join("workers.json")).unwrap(),
            "old workers"
        );
    }

    #[tokio::test]
    async fn a_finished_worker_keeps_its_worktree_and_context_for_follow_up() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let server = ModelServer::start(Arc::new(move |_, body: String| Box::pin(async move {
            if body.contains("You are agent run r1") {
                if body.contains("Review the second pass.") { complete("w2", "Second pass reviewed with the original context.") }
                else { complete("w1", "First pass reviewed.") }
            } else if body.contains("Take over the saved worker") {
                if body.contains("Review the committed files.") { complete("m8", "Ownership moved.") }
                else { tool_call("m7", crew::LIST_AGENTS, serde_json::json!({})) }
            } else if body.contains("Second pass reviewed with the original context.") { complete("m6", "Both passes done.") }
            else if body.contains("Review the second pass.") { tool_call("m5", crew::WAIT_FOR_AGENTS, serde_json::json!({"all":true,"timeout_seconds":10})) }
            else if body.contains("Follow up with r1") { tool_call("m4", crew::MESSAGE_AGENT, serde_json::json!({"to":"r1","message":"Review the second pass."})) }
            else if body.contains("First pass reviewed.") { complete("m3", "First pass done.") }
            else if body.contains("Started r1") { tool_call("m2", crew::WAIT_FOR_AGENTS, serde_json::json!({"all":true,"timeout_seconds":10})) }
            else { tool_call("m1", crew::START_AGENT, serde_json::json!({"agent":WORKER,"task":"Review the committed files.","isolated":true})) }
        }))).await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "test@example.invalid"],
            vec!["config", "user.name", "Test"],
            vec!["commit", "--allow-empty", "-qm", "Initial"],
        ] {
            let status = std::process::Command::new("git")
                .args(args)
                .current_dir(&harness.settings.workspace)
                .status()
                .unwrap();
            assert!(status.success());
        }
        assert!(matches!(
            tokio::time::timeout(
                Duration::from_secs(20),
                harness.turn(Prompt::User("Review it.".into()), &mut inputs)
            )
            .await
            .unwrap(),
            TurnEnd::Answered
        ));
        let first = harness.workflow().subagents()[0].clone();
        let isolated = first.isolated.as_ref().unwrap();
        assert_eq!(isolated.path, harness.session.dir.join("worktrees/r1"));
        assert_eq!(
            isolated.branch.as_deref(),
            Some(format!("arko/{}/r1", harness.session.id).as_str())
        );
        assert!(matches!(
            tokio::time::timeout(
                Duration::from_secs(20),
                harness.turn(Prompt::User("Follow up with r1".into()), &mut inputs)
            )
            .await
            .unwrap(),
            TurnEnd::Answered
        ));
        assert_eq!(summary(&harness), "Both passes done.");
        let second = harness.workflow().subagents()[0].clone();
        assert_eq!(first.run_id, second.run_id);
        assert_eq!(first.workspace, second.workspace);
        assert!(second.isolated.unwrap().path.exists());
        // A failed lead starts a fresh conversation after resume. Its workers
        // still belong to its saved run until the new lead's first tool.
        {
            let mut results = harness.workflow().context().agent_results.write();
            let lead = results
                .iter_mut()
                .rfind(|run| run.agent_name == MAIN)
                .unwrap();
            let mut task = lead.task().unwrap().clone();
            task.set_state(arko_agents::TaskState::Failed {
                reason: "Saved model failure".into(),
                cause: None,
                error_kind: None,
            });
            let mut failed = AgentResult::of_task(lead.agent_name.clone(), task);
            failed.summary = lead.summary.clone();
            failed.error = lead.error.clone();
            *lead = failed;
        }
        harness.workflow().checkpoint().await.unwrap();
        harness.open(true).unwrap();
        assert!(matches!(harness.conversation, Conversation::New));
        assert!(matches!(
            harness
                .turn(
                    Prompt::User("Take over the saved worker".into()),
                    &mut inputs
                )
                .await,
            TurnEnd::Answered
        ));
        assert_eq!(summary(&harness), "Ownership moved.");
        let lead = match &harness.conversation {
            Conversation::Answered(run) => run.agent_run_id,
            _ => unreachable!(),
        };
        assert_eq!(harness.workflow().subagents()[0].caller_run_id, lead);
        harness.crew.as_ref().unwrap().shutdown().await;
    }

    /// The runtime injects reports during a running lead turn without a wait tool.
    #[tokio::test]
    async fn a_worker_report_arrives_at_the_leads_next_tool_boundary() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let worker_release = Arc::new(tokio::sync::Notify::new());
        let lead_release = Arc::new(tokio::sync::Notify::new());
        let hold_worker = worker_release.clone();
        let hold_lead = lead_release.clone();
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            let hold_worker = hold_worker.clone();
            let hold_lead = hold_lead.clone();
            Box::pin(async move {
                if body.contains("You are agent run r1") {
                    hold_worker.notified().await;
                    complete("w1", "The report arrived mid-turn.")
                } else if body.contains("The report arrived mid-turn.") {
                    complete("m3", "I read the report before ending my turn.")
                } else if body.contains("Started r1") {
                    hold_lead.notified().await;
                    tool_call(
                        "m2",
                        message::MESSAGE_USER,
                        serde_json::json!({"message":"Still working."}),
                    )
                } else {
                    tool_call(
                        "m1",
                        crew::START_AGENT,
                        serde_json::json!({"agent":WORKER,"task":"Report while the lead works."}),
                    )
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        let workflow = harness.workflow().clone();
        let release = tokio::spawn(async move {
            worker_release.notify_one();
            while workflow.subagents().iter().all(|run| run.report.is_none()) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            lead_release.notify_one();
        });
        assert!(matches!(
            tokio::time::timeout(
                Duration::from_secs(20),
                harness.turn(Prompt::User("Do both.".into()), &mut inputs)
            )
            .await
            .unwrap(),
            TurnEnd::Answered
        ));
        release.await.unwrap();
        assert_eq!(
            summary(&harness),
            "I read the report before ending my turn."
        );
        assert!(!harness.crew.as_ref().unwrap().has_mail());
        harness.crew.as_ref().unwrap().shutdown().await;
    }

    #[tokio::test]
    async fn resuming_with_pending_reports_wakes_the_idle_prompt() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let release = Arc::new(tokio::sync::Notify::new());
        let hold = release.clone();
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            let hold = hold.clone();
            Box::pin(async move {
                if body.contains("You are agent run r1") {
                    hold.notified().await;
                    complete("w", "A report saved for later.")
                } else if body.contains("A report saved for later.") {
                    complete("m3", "Read the saved report.")
                } else if body.contains("Started r1") {
                    complete("m2", "Waiting in the background.")
                } else {
                    tool_call(
                        "m1",
                        crew::START_AGENT,
                        serde_json::json!({"agent":WORKER,"task":"Save a report."}),
                    )
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        assert!(matches!(
            harness
                .turn(Prompt::User("Start it.".into()), &mut inputs)
                .await,
            TurnEnd::Answered
        ));
        release.notify_one();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !harness.crew.as_ref().unwrap().has_mail() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        harness.crew.as_ref().unwrap().shutdown().await;
        inputs.drain_woken();
        harness.open(true).unwrap();
        assert!(harness.crew.as_ref().unwrap().running().is_empty());
        assert!(harness.crew.as_ref().unwrap().has_mail());
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(2), inputs.next_event(true))
                .await
                .unwrap()
                .0,
            Event::Woken
        ));
        assert!(matches!(
            harness.deliver_news(&mut inputs).await,
            News::Done
        ));
        assert_eq!(summary(&harness), "Read the saved report.");
        harness.crew.as_ref().unwrap().shutdown().await;
    }

    #[tokio::test]
    async fn a_session_with_workers_disabled_resumes_without_a_migration_notice() {
        let server = crate::mock_model::ModelServer::start(Arc::new(move |_, _| {
            Box::pin(async { crate::mock_model::complete("m", "Done.") })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        harness.settings.max_workers = 0;
        harness.crew = None;
        harness
            .main_config
            .tool_config
            .available_tool_names
            .retain(|name| !crew::LEAD_TOOL_NAMES.contains(&name.as_str()));
        harness.open(false).unwrap();
        assert!(matches!(
            harness
                .turn(Prompt::User("Do it.".into()), &mut inputs)
                .await,
            TurnEnd::Answered
        ));
        harness.open(true).unwrap();
        assert!(harness.unoffered.is_none());
        assert!(harness.crew.is_none());
    }

    /// The agent's question is put to the user, and the next line typed
    /// answers it.
    #[tokio::test]
    async fn the_agent_asks_and_the_next_line_answers() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            Box::pin(async move {
                if body.contains("Two spaces, please.") {
                    complete("m2", "Indented with two spaces.")
                } else {
                    tool_call(
                        "m1",
                        ASK_USER_TOOL_NAME,
                        serde_json::json!({"questions": "Tabs or spaces?", "wait": true}),
                    )
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), true);
        let answering = tokio::spawn(async move {
            // The answer is typed once the question is up.
            tokio::time::sleep(Duration::from_millis(300)).await;
            sender
                .send(Input::Line("Two spaces, please.".into()))
                .unwrap();
            sender
        });
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Indent the file.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Indented with two spaces.");
        assert_eq!(question_cards(&harness), 1);
        drop(answering.await.unwrap());
    }

    /// The user's items of the transcript, by their ids, with how each went
    /// and whether it waits.
    fn users_said(feed: &remote::Feed) -> Vec<(u64, String, Option<Delivery>, bool)> {
        feed.subscribe()
            .0
            .items
            .into_iter()
            .filter(|item| item.kind == remote::Kind::User)
            .map(|item| (item.id, item.text, item.delivery, item.pending))
            .collect()
    }

    /// Their texts, how each went and whether it waits.
    fn texts_said(
        said: &[(u64, String, Option<Delivery>, bool)],
    ) -> Vec<(&str, Option<Delivery>, bool)> {
        said.iter()
            .map(|(_, text, delivery, pending)| (text.as_str(), *delivery, *pending))
            .collect()
    }

    /// A message typed while the request that asks is in flight waits, and
    /// the wait that begins with it unread ends for it, so the agent reads
    /// it at once and the question stays open. The answer the user then
    /// sends with the question comes after the message, as they were sent,
    /// and the agent goes on with it without asking again.
    #[tokio::test]
    async fn a_message_typed_before_the_agent_asks_comes_before_the_answer() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let bodies: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let (asking, release) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        let (read, answered) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        let server = ModelServer::start(Arc::new({
            let (bodies, asking, release) = (bodies.clone(), asking.clone(), release.clone());
            let (read, answered) = (read.clone(), answered.clone());
            move |_, body: String| {
                bodies.lock().unwrap().push(body.clone());
                let (asking, release) = (asking.clone(), release.clone());
                let (read, answered) = (read.clone(), answered.clone());
                Box::pin(async move {
                    if body.contains("Two spaces, please.") {
                        complete("m3", "Indented with two spaces.")
                    } else if body.contains("Also check the docs.") {
                        // (The wait ended for the message. The answer comes
                        // while the agent goes on.)
                        read.notify_one();
                        answered.notified().await;
                        tool_call(
                            "m2",
                            crate::message::MESSAGE_USER,
                            serde_json::json!({"message": "Checking the docs."}),
                        )
                    } else {
                        // (The message comes while this request is in flight.)
                        asking.notify_one();
                        release.notified().await;
                        tool_call(
                            "m1",
                            ASK_USER_TOOL_NAME,
                            serde_json::json!({"questions": ["Tabs or spaces?"], "wait": true}),
                        )
                    }
                })
            }
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), true);
        // (As the full-screen view runs it, where a line is the message box's.)
        harness.output.to_feed(harness.feed.clone());
        let feed = harness.feed.clone();
        let typing = tokio::spawn(async move {
            asking.notified().await;
            sender
                .send(Input::Line("Also check the docs.".into()))
                .unwrap();
            until(|| users_said(&feed).iter().any(|(_, _, _, pending)| *pending)).await;
            release.notify_one();
            read.notified().await;
            until(|| users_said(&feed).iter().all(|(_, _, _, pending)| !pending)).await;
            let read = users_said(&feed);
            sender
                .send(Input::Message(crate::ui::Message {
                    text: "Two spaces, please.".into(),
                    answers: vec!["q1".into()],
                    ..Default::default()
                }))
                .unwrap();
            until(|| users_said(&feed).len() == 2).await;
            let sent = users_said(&feed);
            answered.notify_one();
            (sender, read, sent)
        });
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Indent the file.".into()), &mut inputs),
        )
        .await
        .expect("the agent went on with the message and the answer");
        let (_sender, read, sent) = typing.await.unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Indented with two spaces.");
        // The message was read, as the wait ended, before the answer went.
        assert_eq!(
            texts_said(&read),
            [("Also check the docs.", Some(Delivery::Note), false)]
        );
        let bodies = bodies.lock().unwrap().clone();
        assert_eq!(bodies.len(), 3, "no new ask");
        assert!(
            bodies[1].contains(crate::questions::WAIT_MESSAGE),
            "{}",
            bodies[1]
        );
        assert_eq!(question_cards(&harness), 1);
        // The answer after it, as they were sent, and the same items after
        // the agent's read of the answer.
        assert_eq!(sent[..1], read[..]);
        assert_eq!(
            texts_said(&sent)[1],
            ("Two spaces, please.", Some(Delivery::Note), false)
        );
        assert_eq!(users_said(&harness.feed), sent);
    }

    /// An answer the user sends with a question the agent asked without
    /// waiting, while a message they typed before it waits, comes after
    /// that message, which is read with it. Both reach the agent at its next
    /// step, and its read of the message then moves nothing.
    #[tokio::test]
    async fn an_answer_sent_while_a_message_waits_comes_after_it() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let bodies: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let (working, release) = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        let server = ModelServer::start(Arc::new({
            let (bodies, working, release) = (bodies.clone(), working.clone(), release.clone());
            move |_, body: String| {
                bodies.lock().unwrap().push(body.clone());
                let (working, release) = (working.clone(), release.clone());
                Box::pin(async move {
                    if body.contains("Two spaces, please.") {
                        complete("m3", "Indented with two spaces.")
                    } else if body.contains("Asked q1.") {
                        // (Both come while the agent works on.)
                        working.notify_one();
                        release.notified().await;
                        tool_call(
                            "m2",
                            crate::message::MESSAGE_USER,
                            serde_json::json!({"message": "Still working."}),
                        )
                    } else {
                        tool_call(
                            "m1",
                            ASK_USER_TOOL_NAME,
                            serde_json::json!({"questions": ["Tabs or spaces?"], "wait": false}),
                        )
                    }
                })
            }
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), true);
        harness.output.to_feed(harness.feed.clone());
        let feed = harness.feed.clone();
        let typing = tokio::spawn(async move {
            working.notified().await;
            sender
                .send(Input::Line("Also check the docs.".into()))
                .unwrap();
            until(|| users_said(&feed).iter().any(|(_, _, _, pending)| *pending)).await;
            sender
                .send(Input::Message(crate::ui::Message {
                    text: "Two spaces, please.".into(),
                    answers: vec!["q1".into()],
                    ..Default::default()
                }))
                .unwrap();
            until(|| users_said(&feed).len() == 2).await;
            let sent = users_said(&feed);
            release.notify_one();
            (sender, sent)
        });
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Indent the file.".into()), &mut inputs),
        )
        .await
        .expect("the agent went on with the message and the answer");
        let (_sender, sent) = typing.await.unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Indented with two spaces.");
        assert_eq!(
            texts_said(&sent),
            [
                ("Also check the docs.", Some(Delivery::Note), false),
                ("Two spaces, please.", Some(Delivery::Note), false),
            ]
        );
        let last = bodies.lock().unwrap().last().unwrap().clone();
        assert!(last.contains("Also check the docs."), "{last}");
        // (The same items, by their ids, after the agent's read.)
        assert_eq!(users_said(&harness.feed), sent);
    }

    /// The words sent with an approval's answer come after the message the
    /// user typed before them, which is read with them, and the agent's
    /// read of that message later moves nothing.
    #[tokio::test]
    async fn approval_words_come_after_the_message_typed_before_them() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let run = uuid::Uuid::new_v4();
        let _waiter = ask_approval(&harness, run, "reviewer");
        harness
            .feed
            .note("Also check the docs.", Source::Terminal, 7, Vec::new());
        harness.answer_approvals(
            tray_answer(&harness, &[0], "Only for this project."),
            Some(Source::Terminal),
            &mut crate::sending::Reply::default(),
        );
        let said = |harness: &Harness| -> Vec<(u64, String, bool)> {
            harness
                .feed
                .subscribe()
                .0
                .items
                .into_iter()
                .filter(|item| item.kind == crate::remote::Kind::User)
                .map(|item| (item.id, item.text, item.pending))
                .collect()
        };
        let sent = said(&harness);
        let texts: Vec<(&str, bool)> = sent
            .iter()
            .map(|(_, text, pending)| (text.as_str(), *pending))
            .collect();
        assert_eq!(
            texts,
            [
                ("Also check the docs.", false),
                ("Only for this project.", false)
            ]
        );
        let (_, mut updates) = harness.feed.subscribe();
        harness.feed.event(
            &arko_workflows::prelude::WorkflowEvent {
                timestamp: chrono::Utc::now(),
                workflow_run_id: uuid::Uuid::nil(),
                agent_name: MAIN.into(),
                agent_run_id: run,
                event: arko_agents::AgentEvent::ContextInjected {
                    ids: vec!["note:7".into()],
                    bytes: 20,
                },
            },
            None,
        );
        assert_eq!(said(&harness), sent);
        assert!(updates.try_recv().is_err(), "the read changed nothing");
    }

    /// How many question cards the transcript has.
    fn question_cards(harness: &Harness) -> usize {
        let (snapshot, _) = harness.feed.subscribe();
        snapshot
            .items
            .iter()
            .filter(|item| item.kind == crate::remote::Kind::Question)
            .count()
    }

    /// The agent's questions as the feed has them, once the asker's question
    /// reached the harness (as the turn ended, it may come after).
    async fn asked(
        harness: &mut Harness,
        inputs: &mut Inputs,
    ) -> Vec<crate::questions::AgentQuestion> {
        if harness.feed.open_questions().is_empty() {
            match tokio::time::timeout(Duration::from_secs(10), inputs.next_event(false))
                .await
                .unwrap()
                .0
            {
                Event::Question(question) => harness.question_asked(question),
                _ => panic!("expected the agent's question"),
            }
        }
        harness.feed.open_questions()
    }

    fn text_answer(id: &str, text: &str) -> crate::questions::QuestionAnswer {
        crate::questions::QuestionAnswer::new(
            id,
            crate::questions::Answer {
                text: Some(text.into()),
                ..Default::default()
            },
        )
    }

    fn chose(id: &str, choice: &str) -> crate::questions::QuestionAnswer {
        crate::questions::QuestionAnswer::new(
            id,
            crate::questions::Answer {
                choices: vec![choice.into()],
                ..Default::default()
            },
        )
    }

    fn answers(given: Vec<crate::questions::QuestionAnswer>) -> crate::questions::Answers {
        crate::questions::Answers { answers: given }
    }

    fn one_question(id: &str, text: &str) -> Vec<arko_agents::questions::AskedQuestion> {
        vec![arko_agents::questions::AskedQuestion {
            id: id.into(),
            question: arko_agents::questions::Question {
                question: text.into(),
                ..Default::default()
            },
        }]
    }

    /// Code that asks and waits gets the answer itself, as its call's
    /// result, and the agent gets no note of it. A call stopped after the
    /// answer came and before it took it lets the note go, so the agent
    /// gets the answer as a note after all. A wait of the agent's own gets
    /// WAIT_ANSWERED and the note.
    #[tokio::test]
    async fn a_wait_in_code_gets_the_answer_itself_and_no_note() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let run = uuid::Uuid::new_v4();
        harness.feed.questions_run(Some(run));
        let (sender, mut questions) = mpsc::unbounded_channel();
        let asker = Arc::new(Asker {
            questions: Some(sender),
            feed: Some(harness.feed.clone()),
            workflow: Default::default(),
            approvals: crate::approvals::Approvals::none(),
        });
        let notes_of = |harness: &Harness| {
            harness
                .workflow()
                .notes()
                .into_iter()
                .filter(|posted| posted.note.run == Some(run))
                .map(|posted| posted.note.text)
                .collect::<Vec<_>>()
        };
        let mut posted = Vec::new();
        for (id, in_call, stopped) in [
            ("q1", true, false),
            ("q2", true, true),
            ("q3", false, false),
        ] {
            let mut req = request("Tabs?");
            req.agent_run_id = run;
            req.asked = one_question(id, "Tabs?");
            let asking = tokio::spawn({
                let asker = asker.clone();
                async move {
                    if in_call {
                        asker.respond_in_call(req).await
                    } else {
                        asker.respond(req).await
                    }
                }
            });
            harness.question_asked(questions.recv().await.unwrap());
            assert!(
                harness
                    .answer_questions(
                        answers(vec![text_answer(id, "Tabs")]),
                        &mut crate::sending::Reply::default()
                    )
                    .is_some()
            );
            let note = format!("The user answered {id}.\n{id} Tabs? Tabs");
            if stopped {
                // Stopped with the answer sent and not read.
                asking.abort();
                let _ = asking.await;
            } else {
                let got = asking.await.unwrap().unwrap();
                assert_eq!(
                    got,
                    if in_call {
                        note.clone()
                    } else {
                        crate::questions::WAIT_ANSWERED.to_string()
                    }
                );
            }
            harness.settle_answer_notes();
            if stopped || !in_call {
                posted.push(note);
            }
            assert_eq!(notes_of(&harness), posted, "{id}");
        }
    }

    /// Code whose question was answered just after the task recorded it,
    /// before its wait came, still gets the answer itself.
    #[tokio::test]
    async fn a_wait_in_code_that_comes_after_its_answer_gets_it() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let run = uuid::Uuid::new_v4();
        harness.feed.questions_run(Some(run));
        let (sender, mut questions) = mpsc::unbounded_channel();
        let asker = Arc::new(Asker {
            questions: Some(sender),
            feed: Some(harness.feed.clone()),
            workflow: Default::default(),
            approvals: crate::approvals::Approvals::none(),
        });
        harness.feed.record_asked(run, &one_question("q1", "Tabs?"));
        assert!(
            harness
                .answer_questions(
                    answers(vec![text_answer("q1", "Tabs")]),
                    &mut crate::sending::Reply::default()
                )
                .is_some()
        );
        let mut req = request("Tabs?");
        req.agent_run_id = run;
        req.asked = one_question("q1", "Tabs?");
        let asking = tokio::spawn({
            let asker = asker.clone();
            async move { asker.respond_in_call(req).await }
        });
        harness.question_asked(questions.recv().await.unwrap());
        assert_eq!(
            asking.await.unwrap().unwrap(),
            "The user answered q1.\nq1 Tabs? Tabs"
        );
    }

    /// An asker that puts its questions on the returned channel, with
    /// `harness`'s feed and workflow.
    fn asker_of(harness: &Harness) -> (Arc<Asker>, mpsc::UnboundedReceiver<Question>) {
        let (sender, questions) = mpsc::unbounded_channel();
        let asker = Arc::new(Asker {
            questions: Some(sender),
            feed: Some(harness.feed.clone()),
            workflow: std::sync::Mutex::new(
                harness
                    .workflow
                    .as_ref()
                    .map(Arc::downgrade)
                    .unwrap_or_default(),
            ),
            approvals: crate::approvals::Approvals::none(),
        });
        (asker, questions)
    }

    /// An answer whose wait in code is dropped while the answer is handed
    /// to it, from another thread at any moment, is never lost: it's either
    /// taken or posted as a note.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_answer_handed_to_a_wait_dropped_meanwhile_is_never_lost() {
        use std::task::{Context, Waker};
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let (asker, mut questions) = asker_of(&harness);
        let mut target_ns: u64 = 100_000;
        for round in 0..300usize {
            let run = uuid::Uuid::new_v4();
            harness.feed.questions_run(Some(run));
            let mut req = request("Tabs?");
            req.agent_run_id = run;
            req.asked = one_question("q1", "Tabs?");
            let mut asking = Box::pin({
                let asker = asker.clone();
                async move { asker.respond_in_call(req).await }
            });
            let mut context = Context::from_waker(Waker::noop());
            assert!(asking.as_mut().poll(&mut context).is_pending());
            harness.question_asked(questions.try_recv().unwrap());
            let marker = format!("answer {round}");
            let barrier = Arc::new(std::sync::Barrier::new(2));
            let delay_ns = (target_ns * (round % 100) as u64) / 100;
            let dropper = std::thread::spawn({
                let barrier = barrier.clone();
                move || {
                    barrier.wait();
                    let start = Instant::now();
                    while (start.elapsed().as_nanos() as u64) < delay_ns {
                        std::hint::spin_loop();
                    }
                    drop(asking);
                }
            });
            barrier.wait();
            let began = Instant::now();
            assert!(
                harness
                    .answer_questions(
                        answers(vec![text_answer("q1", &marker)]),
                        &mut crate::sending::Reply::default()
                    )
                    .is_some()
            );
            target_ns = (target_ns * 7 + (began.elapsed().as_nanos() as u64).max(50_000)) / 8;
            dropper.join().unwrap();
            harness.settle_answer_notes();
            let posted =
                harness.workflow().notes().into_iter().any(|posted| {
                    posted.note.run == Some(run) && posted.note.text.contains(&marker)
                });
            let kept = harness
                .feed
                .queued_notes(run)
                .into_iter()
                .any(|pending| pending.note.contains(&marker));
            assert!(posted || kept, "round {round}: the answer was lost");
        }
    }

    /// An answer whose wait in code is stopped before it read it goes to
    /// the agent as a note at once, for its next step, not after the turn.
    #[tokio::test]
    async fn an_answer_a_stopped_wait_never_read_is_posted_at_once() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let run = uuid::Uuid::new_v4();
        harness.feed.questions_run(Some(run));
        let (asker, mut questions) = asker_of(&harness);
        let mut req = request("Tabs?");
        req.agent_run_id = run;
        req.asked = one_question("q1", "Tabs?");
        let asking = tokio::spawn({
            let asker = asker.clone();
            async move { asker.respond_in_call(req).await }
        });
        harness.question_asked(questions.recv().await.unwrap());
        assert!(
            harness
                .answer_questions(
                    answers(vec![text_answer("q1", "Tabs")]),
                    &mut crate::sending::Reply::default()
                )
                .is_some()
        );
        asking.abort();
        let _ = asking.await;
        let posted: Vec<String> = harness
            .workflow()
            .notes()
            .into_iter()
            .filter(|posted| posted.note.run == Some(run))
            .map(|posted| posted.note.text)
            .collect();
        assert_eq!(posted, ["The user answered q1.\nq1 Tabs? Tabs"]);
    }

    /// Code whose questions were answered in two messages before its wait
    /// came gets both answers.
    #[tokio::test]
    async fn a_wait_in_code_after_answers_in_two_messages_gets_both() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let run = uuid::Uuid::new_v4();
        harness.feed.questions_run(Some(run));
        let (asker, mut questions) = asker_of(&harness);
        let mut asked = one_question("q1", "Tabs?");
        asked.extend(one_question("q2", "Width?"));
        harness.feed.record_asked(run, &asked);
        for (id, answer) in [("q1", "Tabs"), ("q2", "4")] {
            assert!(
                harness
                    .answer_questions(
                        answers(vec![text_answer(id, answer)]),
                        &mut crate::sending::Reply::default()
                    )
                    .is_some()
            );
        }
        let mut req = request("Tabs? Width?");
        req.agent_run_id = run;
        req.asked = asked;
        let asking = tokio::spawn({
            let asker = asker.clone();
            async move { asker.respond_in_call(req).await }
        });
        harness.question_asked(questions.recv().await.unwrap());
        let got = asking.await.unwrap().unwrap();
        assert!(
            got.contains("q1 Tabs? Tabs") && got.contains("q2 Width? 4"),
            "{got}"
        );
    }

    /// The agent's question `id` of conversation `run`, asked without
    /// waiting, as the asker passes it on.
    fn ask_later(harness: &mut Harness, run: uuid::Uuid, id: &str, text: &str) {
        harness.question_asked(Question {
            run,
            asked: one_question(id, text),
            answer: None,
        });
    }

    /// A request in the approval tray to save a worker profile named
    /// `name`, which conversation `run` waits for, and where its answer
    /// comes.
    fn ask_approval(harness: &Harness, run: uuid::Uuid, name: &str) -> crate::approvals::Waiter {
        let profile = crate::profiles::Profile::new(name, "Reviews");
        crate::approvals::Approvals::new(Some(harness.feed.clone()), true, None)
            .ask(
                run,
                None,
                crate::approvals::Approval::Profile(crate::profiles::approval(
                    &profile,
                    crate::profiles::Place::User,
                )),
            )
            .unwrap()
    }

    /// The tray's answer that approves those of the requests waiting whose
    /// place is in `approved` and rejects the others, with `words`.
    fn tray_answer(
        harness: &Harness,
        approved: &[usize],
        words: &str,
    ) -> crate::approvals::ApprovalAnswers {
        let requests = harness.feed.approvals();
        crate::approvals::ApprovalAnswers::of(
            &requests,
            |id| {
                approved
                    .iter()
                    .any(|at| requests.get(*at).is_some_and(|request| request.id == id))
            },
            |_| false,
            words,
        )
    }

    /// Asked without waiting, the questions don't stop the turn. Answers
    /// from the panel reach the idle agent as one note, which starts a turn
    /// as a worker's report does. A message names the questions still
    /// open, and one sent with them attached answers them. "Not now"
    /// dismisses the rest, and every card follows.
    #[tokio::test]
    async fn questions_asked_without_waiting_are_answered_later() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        use crate::questions::QuestionState;
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            Box::pin(async move {
                if body.contains("The user answered q1.") {
                    complete("m3", "Used spaces.")
                } else if body.contains("Asked q1 and q2.") {
                    complete("m2", "Asked, and going on.")
                } else {
                    tool_call(
                        "m1",
                        ASK_USER_TOOL_NAME,
                        serde_json::json!({"questions": [
                            {"question": "Tabs or spaces?", "choices": ["Tabs", "Spaces"], "default": "Spaces"},
                            {"question": "Push now?", "default": "not yet"}
                        ], "wait": false}),
                    )
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Indent the file.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Asked, and going on.");
        let open = asked(&mut harness, &mut inputs).await;
        assert_eq!(
            open.iter().map(|q| q.id.as_str()).collect::<Vec<_>>(),
            ["q1", "q2"]
        );
        // The user sees them numbered in their ask.
        assert_eq!(
            open.iter().map(|q| q.numbered()).collect::<Vec<_>>(),
            ["1. Tabs or spaces?", "2. Push now?"]
        );
        assert_eq!(open[0].choices, ["Tabs", "Spaces"]);
        assert!(!open[0].waits);
        // The status has them.
        let reading = remote::Meter::read(harness.gauges.as_ref());
        assert_eq!(reading.questions, open);

        // A message without them names them at its end.
        assert_eq!(
            harness.reply_text("Hello.", &[]).text().as_deref(),
            Some("Hello.\n\n(Still open: q1 and q2.)")
        );
        // The panel's answer to q1 goes to the idle agent in a turn.
        let note = harness
            .answer_questions(
                answers(vec![chose("q1", "Spaces")]),
                &mut crate::sending::Reply::default(),
            )
            .unwrap();
        assert_eq!(
            note,
            "The user answered q1.\nq1 Tabs or spaces? Spaces\nStill open: q2."
        );
        let news = tokio::time::timeout(
            Duration::from_secs(30),
            harness.deliver_answers(&mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(news, News::Done));
        assert_eq!(summary(&harness), "Used spaces.");
        // The answers' turn has no line saying they go to the agent.
        assert!(
            !shown(&harness.feed)
                .iter()
                .any(|(kind, _, _)| kind == "notice"),
            "{:?}",
            shown(&harness.feed)
        );
        // It reached the agent, so it isn't kept for the next turn.
        let run = harness.conversations.current_run().unwrap();
        assert!(harness.feed.queued_notes(run).is_empty());
        let card = harness.feed.questions()[0].item;
        let states = |harness: &Harness| {
            harness
                .feed
                .card_questions(card)
                .into_iter()
                .map(|question| question.state)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            states(&harness),
            [
                QuestionState::Answered {
                    answer: "Spaces".into()
                },
                QuestionState::Open
            ]
        );
        // A message with q2 attached answers it.
        assert_eq!(
            harness
                .reply_text("Not yet.", &["q2".into()])
                .text()
                .as_deref(),
            Some("(This message answers q2.)\nNot yet.")
        );
        assert_eq!(states(&harness)[1], QuestionState::AnsweredInMessage);
        assert_eq!(
            harness
                .reply_text("Thanks.", &["q2".into()])
                .text()
                .as_deref(),
            Some("Thanks.")
        );
        // "Not now" dismisses the questions it names, and the agent hears
        // so.
        ask_later(&mut harness, run, "q3", "Which branch?");
        assert_eq!(
            harness
                .dismiss_questions(vec!["q3".into()], &mut crate::sending::Reply::default())
                .as_deref(),
            Some("The user dismissed q3.")
        );
        assert!(harness.feed.open_questions().is_empty());
        assert!(
            harness
                .dismiss_questions(vec!["q3".into()], &mut crate::sending::Reply::default())
                .is_none()
        );
        assert!(
            harness
                .dismiss_questions(Vec::new(), &mut crate::sending::Reply::default())
                .is_none()
        );
    }

    /// While the agent works, the panel's answers reach it as a note at its
    /// next step.
    #[tokio::test]
    async fn answers_reach_a_working_agent_as_a_note() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            Box::pin(async move {
                if body.contains("The user answered q1.") {
                    complete("m3", "Used the answer.")
                } else if body.contains("Asked q1.") {
                    // Working, until the answer comes.
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    tool_call(
                        "m2",
                        crate::message::MESSAGE_USER,
                        serde_json::json!({"message": "Still working."}),
                    )
                } else {
                    tool_call(
                        "m1",
                        ASK_USER_TOOL_NAME,
                        serde_json::json!({"questions": ["Tabs or spaces?"], "wait": false}),
                    )
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), true);
        let feed = harness.feed.clone();
        let answering = tokio::spawn(async move {
            while feed.open_questions().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            sender
                .send(Input::AnswerQuestions(answers(vec![text_answer(
                    "q1", "Tabs",
                )])))
                .unwrap();
            sender
        });
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Indent the file.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Used the answer.");
        let run = harness.conversations.current_run().unwrap();
        assert!(
            harness.feed.queued_notes(run).is_empty(),
            "the agent read it"
        );
        drop(answering.await.unwrap());
    }

    /// A question waits by default and takes the panel's answer at once,
    /// as the note.
    #[tokio::test]
    async fn a_question_waits_by_default_and_takes_the_panels_answer() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            Box::pin(async move {
                if body.contains("q1 Push now? You decide (you said you'd assume: not yet)") {
                    complete("m2", "Not pushing yet.")
                } else {
                    tool_call(
                        "m1",
                        ASK_USER_TOOL_NAME,
                        serde_json::json!({
                            "questions": [{"question": "Push now?", "default": "not yet"}]
                        }),
                    )
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), true);
        let feed = harness.feed.clone();
        let answering = tokio::spawn(async move {
            // (The question is open as its task records it, and waited
            // for once the wait comes.)
            while !feed
                .open_questions()
                .first()
                .is_some_and(|question| question.waits)
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            sender
                .send(Input::AnswerQuestions(answers(vec![
                    crate::questions::QuestionAnswer::new(
                        "q1",
                        crate::questions::Answer {
                            you_decide: true,
                            ..Default::default()
                        },
                    ),
                ])))
                .unwrap();
            sender
        });
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Ship it?".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Not pushing yet.");
        assert!(harness.waiting.is_empty());
        drop(answering.await.unwrap());
    }

    /// The approval tray and the agent's questions are answered apart. An
    /// answer from the panel leaves the tray's request waiting, and the
    /// tray's answer leaves the question open. A message sent while a
    /// request waits is an ordinary message, which answers neither.
    #[tokio::test]
    async fn approvals_and_questions_are_answered_apart() {
        use crate::approvals::Answer;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let run = uuid::Uuid::new_v4();
        ask_later(&mut harness, run, "q1", "Push now?");
        let mut waiter = ask_approval(&harness, run, "reviewer");
        assert_eq!(harness.feed.open_questions().len(), 1, "not a question");
        let note = harness
            .answer_questions(
                answers(vec![text_answer("q1", "No")]),
                &mut crate::sending::Reply::default(),
            )
            .unwrap();
        assert_eq!(note, "The user answered q1.\nq1 Push now? No");
        assert!(waiter.receiver().try_recv().is_err());
        ask_later(&mut harness, run, "q2", "Which branch?");
        assert_eq!(
            harness.reply_text("Hold on.", &[]),
            crate::asking::Replied::Plain {
                text: "Hold on.\n\n(Still open: q2.)".into(),
                settled: false
            }
        );
        assert!(waiter.receiver().try_recv().is_err());
        harness.answer_approvals(
            tray_answer(&harness, &[0], ""),
            Some(Source::Terminal),
            &mut crate::sending::Reply::default(),
        );
        assert_eq!(
            waiter.receiver().try_recv().unwrap(),
            Answer::Approved {
                words: None,
                option: false
            }
        );
        assert!(harness.feed.approvals().is_empty());
        assert_eq!(harness.feed.open_questions().len(), 1, "q2 stays open");
        assert!(harness.waiting.is_empty());
    }

    /// The words the user types beside a choice or "You decide" reach the
    /// agent and the question's record.
    #[tokio::test]
    async fn words_typed_beside_a_pick_reach_the_agent_and_the_record() {
        use crate::questions::{Answer, QuestionAnswer, QuestionState};
        use arko_agents::questions::{AskedQuestion, Question as Asked};
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let asked = |id: &str, question: &str, choices: &[&str], default: &str| AskedQuestion {
            id: id.into(),
            question: Asked {
                question: question.into(),
                choices: choices.iter().map(|choice| choice.to_string()).collect(),
                default: Some(default.into()),
                ..Default::default()
            },
        };
        harness.question_asked(Question {
            run: uuid::Uuid::new_v4(),
            asked: vec![
                asked("q1", "Tabs or spaces?", &["Tabs", "Spaces"], "Spaces"),
                asked("q2", "Push now?", &[], "not yet"),
            ],
            answer: None,
        });
        let note = harness
            .answer_questions(
                answers(vec![
                    QuestionAnswer::new(
                        "q1",
                        Answer {
                            choices: vec!["Tabs".into()],
                            text: Some("2 wide".into()),
                            you_decide: false,
                        },
                    ),
                    QuestionAnswer::new(
                        "q2",
                        Answer {
                            choices: Vec::new(),
                            text: Some("ask Bob first".into()),
                            you_decide: true,
                        },
                    ),
                ]),
                &mut crate::sending::Reply::default(),
            )
            .unwrap();
        assert_eq!(
            note,
            "The user answered q1 and q2.\n\
             q1 Tabs or spaces? Tabs, plus “2 wide”\n\
             q2 Push now? You decide (you said you'd assume: not yet), plus “ask Bob first”"
        );
        let card = harness.feed.questions()[0].item;
        let states: Vec<QuestionState> = harness
            .feed
            .card_questions(card)
            .into_iter()
            .map(|question| question.state)
            .collect();
        assert_eq!(
            states,
            [
                QuestionState::Answered {
                    answer: "Tabs, plus “2 wide”".into()
                },
                QuestionState::Answered {
                    answer: "You decide, plus “ask Bob first”".into()
                },
            ]
        );
    }

    /// Requests that come together share the tray, and one answer settles
    /// them all. Those selected are approved and the others rejected, each
    /// with the words the message box held, which the transcript shows as
    /// the user's answer. Words too long to send settle nothing, and an
    /// answer to requests no longer waiting is dropped.
    #[tokio::test]
    async fn a_batch_of_approvals_is_answered_at_once() {
        use crate::approvals::Answer;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let run = uuid::Uuid::new_v4();
        let mut waiters: Vec<_> = ["reviewer", "tester", "judge"]
            .into_iter()
            .map(|name| ask_approval(&harness, run, name))
            .collect();
        let requests = harness.feed.approvals();
        assert_eq!(requests.len(), 3);
        assert!(
            requests
                .iter()
                .all(|request| request.batch == requests[0].batch)
        );
        let long = "y".repeat(crate::approvals::MAX_APPROVAL_WORDS + 1);
        harness.answer_approvals(
            tray_answer(&harness, &[0, 2], &long),
            Some(Source::Terminal),
            &mut crate::sending::Reply::default(),
        );
        assert_eq!(harness.feed.approvals().len(), 3, "nothing settled");
        assert!(has(
            &harness.feed,
            "notice",
            "Your words are too long to send. Shorten them to 16 KB.",
            ""
        ));
        harness.answer_approvals(
            tray_answer(&harness, &[0, 2], " Keep them small. "),
            Some(Source::Web),
            &mut crate::sending::Reply::default(),
        );
        let words = Some("Keep them small.".to_string());
        let answers: Vec<Answer> = waiters
            .iter_mut()
            .map(|waiter| waiter.receiver().try_recv().unwrap())
            .collect();
        assert_eq!(
            answers,
            [
                Answer::Approved {
                    words: words.clone(),
                    option: false
                },
                Answer::Rejected {
                    words: words.clone()
                },
                Answer::Approved {
                    words,
                    option: false
                },
            ]
        );
        assert!(harness.feed.approvals().is_empty());
        assert!(has(&harness.feed, "user", "Keep them small.", "answer"));
        let stale = crate::approvals::ApprovalAnswers::of(&requests, |_| true, |_| false, "");
        harness.answer_approvals(
            stale,
            Some(Source::Terminal),
            &mut crate::sending::Reply::default(),
        );
        assert!(has(
            &harness.feed,
            "notice",
            "Those approvals are no longer open.",
            ""
        ));
    }

    /// `/approve` and `/reject` answer the tray at the line prompt.
    /// `/approve 2 WORDS` approves the second request with the words after
    /// the numbers and rejects the rest, `2+` turns its option on, and
    /// `/reject WORDS` rejects them all.
    #[tokio::test]
    async fn the_line_prompt_answers_the_tray_with_commands() {
        use crate::approvals::{Answer, Approval, Approvals, BillingApproval};
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let run = uuid::Uuid::new_v4();
        assert!(harness.live_command("/reject", Source::Terminal));
        assert!(has(&harness.feed, "notice", "No approvals wait.", ""));
        let mut profile = ask_approval(&harness, run, "reviewer");
        let mut billing = Approvals::new(Some(harness.feed.clone()), true, None)
            .ask(
                run,
                None,
                Approval::WorkerBilling(BillingApproval {
                    model: "Opus 5.5".into(),
                    ..BillingApproval::default()
                }),
            )
            .unwrap();
        assert!(harness.live_command("/approve 3", Source::Terminal));
        assert!(has(
            &harness.feed,
            "notice",
            "There's no approval 3. The tray holds 2.",
            ""
        ));
        assert!(harness.live_command("/approve 2+ only this once", Source::Terminal));
        assert_eq!(
            profile.receiver().try_recv().unwrap(),
            Answer::Rejected {
                words: Some("only this once".into())
            }
        );
        assert_eq!(
            billing.receiver().try_recv().unwrap(),
            Answer::Approved {
                words: Some("only this once".into()),
                option: true
            }
        );
        let mut again = ask_approval(&harness, run, "tester");
        assert!(harness.live_command("/reject", Source::Terminal));
        assert_eq!(
            again.receiver().try_recv().unwrap(),
            Answer::Rejected { words: None }
        );
    }

    /// A question without ids (a host's own `ask_user`, or a wait saved by
    /// an older version) takes the user's words as its answer, from the
    /// panel or the line typed at the line prompt.
    #[tokio::test]
    async fn a_question_without_ids_takes_the_users_words() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let run = uuid::Uuid::new_v4();
        for from_panel in [true, false] {
            let (answer, mut answered) = tokio::sync::oneshot::channel();
            harness.question_asked(Question {
                run,
                asked: one_question(crate::questions::PLAIN_ID, "Which file?"),
                answer: Some(crate::inputs::Answering::Text(answer)),
            });
            let id = harness.feed.open_questions()[0].id.clone();
            assert!(!crate::questions::is_agent_id(&id));
            if from_panel {
                assert!(
                    harness
                        .answer_questions(
                            answers(vec![text_answer(&id, "main.rs")]),
                            &mut crate::sending::Reply::default()
                        )
                        .is_none()
                );
            } else {
                let line = harness.line_answers();
                assert_eq!(line, std::slice::from_ref(&id));
                assert_eq!(harness.reply_text("main.rs", &line).text(), None);
            }
            assert_eq!(answered.try_recv().unwrap(), "main.rs");
            assert!(harness.waiting.is_empty());
        }
    }

    /// The agent's closing of a question its ask hadn't brought to the
    /// harness yet closes it once it comes, and an answer to a question
    /// already closed (or answered) is dropped. The first to settle it
    /// wins, so two front ends answering the same question answer it once.
    #[tokio::test]
    async fn the_first_to_settle_a_question_wins() {
        use crate::questions::QuestionState;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let run = uuid::Uuid::new_v4();
        harness.feed.questions_run(Some(run));
        // Closed before its ask arrives.
        harness.feed.event(
            &arko_workflows::WorkflowEvent {
                timestamp: chrono::Utc::now(),
                workflow_run_id: uuid::Uuid::nil(),
                agent_name: MAIN.into(),
                agent_run_id: run,
                event: arko_agents::AgentEvent::QuestionsClosed {
                    ids: vec!["q1".into()],
                    why: Some("Found it".into()),
                },
            },
            None,
        );
        ask_later(&mut harness, run, "q1", "Which file?");
        assert!(harness.feed.open_questions().is_empty());
        assert_eq!(
            harness.feed.questions()[0].state,
            QuestionState::Closed {
                why: Some("Found it".into())
            }
        );
        // An answer to it comes too late.
        assert!(
            harness
                .answer_questions(
                    answers(vec![text_answer("q1", "main.rs")]),
                    &mut crate::sending::Reply::default()
                )
                .is_none()
        );
        // Answered first, the agent's closing changes nothing, and the
        // second answer is dropped.
        ask_later(&mut harness, run, "q2", "Tabs?");
        let first = harness.answer_questions(
            answers(vec![text_answer("q2", "Tabs"), text_answer("q2", "Spaces")]),
            &mut crate::sending::Reply::default(),
        );
        assert_eq!(first.unwrap(), "The user answered q2.\nq2 Tabs? Tabs");
        assert!(
            harness
                .answer_questions(
                    answers(vec![text_answer("q2", "Tabs")]),
                    &mut crate::sending::Reply::default()
                )
                .is_none()
        );
        harness.feed.event(
            &arko_workflows::WorkflowEvent {
                timestamp: chrono::Utc::now(),
                workflow_run_id: uuid::Uuid::nil(),
                agent_name: MAIN.into(),
                agent_run_id: run,
                event: arko_agents::AgentEvent::QuestionsClosed {
                    ids: vec!["q2".into()],
                    why: None,
                },
            },
            None,
        );
        assert_eq!(
            harness.feed.questions()[1].state,
            QuestionState::Answered {
                answer: "Tabs".into()
            }
        );
    }

    /// A message sent with questions attached answers only those. When
    /// they were dismissed meanwhile, it doesn't answer the question the
    /// agent waits for instead. An answer to an old page's card that has
    /// no question open any more is dropped.
    #[tokio::test]
    async fn an_attached_message_answers_only_its_questions() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let run = uuid::Uuid::new_v4();
        ask_later(&mut harness, run, "q1", "Tabs?");
        let card = harness.feed.open_questions()[0].item;
        assert!(
            harness
                .dismiss_questions(vec!["q1".into()], &mut crate::sending::Reply::default())
                .is_some()
        );
        assert_eq!(
            harness.reply_text("Yes.", &["q1".into()]).text().as_deref(),
            Some("Yes.")
        );
        assert_eq!(harness.card_answered(card), None);
    }

    /// The questions shown are the current conversation's, and an answer
    /// or dismissal names only those. Another conversation's question with
    /// the same id (a session saved before ids were the session's) is
    /// left alone.
    #[tokio::test]
    async fn answers_reach_only_the_current_conversations_questions() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let (first, second) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        ask_later(&mut harness, first, "q1", "Tabs?");
        harness.feed.questions_run(Some(second));
        ask_later(&mut harness, second, "q1", "Which branch?");
        harness.feed.questions_run(Some(first));
        let note = harness
            .answer_questions(
                answers(vec![text_answer("q1", "Tabs")]),
                &mut crate::sending::Reply::default(),
            )
            .unwrap();
        assert_eq!(note, "The user answered q1.\nq1 Tabs? Tabs");
        assert!(
            harness
                .dismiss_questions(vec!["q1".into()], &mut crate::sending::Reply::default())
                .is_none()
        );
        assert_eq!(harness.feed.open_questions_of(second).len(), 1);
        assert_eq!(harness.feed.queued_notes(first).len(), 1);
        assert!(harness.feed.queued_notes(second).is_empty());
    }

    /// The answers kept for a conversation go to its run alone, as notes
    /// for that run. A new conversation's turn (after /new) doesn't get
    /// them, and the conversation, gone back to (/resume), does, once each.
    #[tokio::test]
    async fn kept_answers_go_to_their_own_conversation() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
        let server = ModelServer::start(Arc::new({
            let bodies = bodies.clone();
            move |_, body: String| {
                bodies.lock().unwrap().push(body.clone());
                Box::pin(async move {
                    if body.contains("The user answered q1.") {
                        complete("m4", "Got them.")
                    } else if body.contains("Something else.") {
                        complete("m3", "Other.")
                    } else if body.contains("Asked q1 and q2.") {
                        complete("m2", "Asked.")
                    } else {
                        tool_call(
                            "m1",
                            ASK_USER_TOOL_NAME,
                            serde_json::json!({"questions": ["Tabs?", "Push now?"], "wait": false}),
                        )
                    }
                })
            }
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
        asked(&mut harness, &mut inputs).await;
        let first_run = harness.conversations.current_run().unwrap();
        assert!(
            harness
                .answer_questions(
                    answers(vec![text_answer("q1", "Tabs")]),
                    &mut crate::sending::Reply::default()
                )
                .is_some()
        );
        assert!(
            harness
                .dismiss_questions(vec!["q2".into()], &mut crate::sending::Reply::default())
                .is_some()
        );
        let first = std::mem::replace(&mut harness.conversation, Conversation::New);
        harness.new_conversation();
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Something else.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Other.", "the other run got no answer");
        harness.conversation = first;
        harness.show_questions_of(Some(first_run));
        let news = tokio::time::timeout(
            Duration::from_secs(30),
            harness.deliver_answers(&mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(news, News::Done));
        assert_eq!(summary(&harness), "Got them.");
        let last = bodies.lock().unwrap().last().unwrap().clone();
        assert_eq!(last.matches("The user answered q1.").count(), 1, "{last}");
        assert_eq!(last.matches("The user dismissed q2.").count(), 1, "{last}");
        assert!(harness.feed.queued_notes(first_run).is_empty());
    }

    /// A kept answer whose workflow note is lost (Arko stopped before the
    /// workflow saved it) is posted again as the session opens, a wait a
    /// resumed task takes up again for answered questions gets the reply
    /// that their note follows, and a question its task holds open that
    /// the session lost is open again.
    #[tokio::test]
    async fn an_answer_survives_a_restart() {
        let temp = tempfile::tempdir().unwrap();
        let kept = temp.path().join(crate::questions::FILE);
        let run = uuid::Uuid::new_v4();
        {
            let (mut harness, _inputs, _sender) =
                harness(&temp.path().join("one"), LLMClient::new(), true);
            harness.feed.keep_questions(kept.clone());
            ask_later(&mut harness, run, "q1", "Tabs?");
            assert!(
                harness
                    .answer_questions(
                        answers(vec![text_answer("q1", "Tabs")]),
                        &mut crate::sending::Reply::default()
                    )
                    .is_some()
            );
        }
        let (mut harness, _inputs, _sender) =
            harness(&temp.path().join("two"), LLMClient::new(), true);
        harness.feed.keep_questions(kept);
        harness.feed.questions_run(Some(run));
        let note = "The user answered q1.\nq1 Tabs? Tabs";
        assert_eq!(harness.feed.queued_notes(run)[0].note, note);
        harness.settle_answer_notes();
        let carried = |harness: &Harness| {
            harness
                .workflow()
                .notes()
                .into_iter()
                .filter(|posted| posted.note.text == note && posted.note.run == Some(run))
                .count()
        };
        assert_eq!(carried(&harness), 1, "posted again, once");
        harness.settle_answer_notes();
        assert_eq!(carried(&harness), 1);
        // The task waited for it, and its wait comes back.
        let (answer, mut answered) = tokio::sync::oneshot::channel();
        harness.question_asked(Question {
            run,
            asked: one_question("q1", "Tabs?"),
            answer: Some(crate::inputs::Answering::Text(answer)),
        });
        assert_eq!(
            answered.try_recv().unwrap(),
            crate::questions::WAIT_ANSWERED
        );
        assert!(harness.waiting.is_empty());
        assert_eq!(carried(&harness), 1);
        // A question the task holds open that the session lost.
        harness
            .feed
            .questions_found(run, &one_question("q4", "Which branch?"));
        assert_eq!(harness.feed.open_questions()[0].id, "q4");
    }

    /// An answer stays kept until its run is given its note, by the
    /// workflow's own count, not by what the conversation's text holds, and a
    /// wait that the turn's stop dropped doesn't count. Each answer reaches
    /// the agent once.
    #[tokio::test]
    async fn an_answer_is_kept_until_its_run_is_given_it() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
        let server = ModelServer::start(Arc::new({
            let bodies = bodies.clone();
            move |_, body: String| {
                bodies.lock().unwrap().push(body.clone());
                Box::pin(async move {
                    if body.contains("The user answered q") {
                        complete("m3", "Noted.")
                    } else if body.contains("Asked q1.") {
                        complete("m2", "Asked.")
                    } else {
                        tool_call(
                            "m1",
                            ASK_USER_TOOL_NAME,
                            serde_json::json!({"questions": ["Tabs or spaces?"], "wait": false}),
                        )
                    }
                })
            }
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let kept = temp.path().join(crate::questions::FILE);
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        harness.feed.keep_questions(kept.clone());
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Start.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        asked(&mut harness, &mut inputs).await;
        let run = harness.conversations.current_run().unwrap();
        // The task waits for q1 (as a resumed task would). The answer's
        // note is posted, the wait hears it follows, and the turn's stop
        // drops the wait before the task takes anything.
        let (answer, answered) = tokio::sync::oneshot::channel();
        harness.question_asked(Question {
            run,
            asked: one_question("q1", "Tabs or spaces?"),
            answer: Some(crate::inputs::Answering::Text(answer)),
        });
        assert_eq!(question_cards(&harness), 1, "the wait keeps the ask's card");
        assert!(
            harness
                .answer_questions(
                    answers(vec![text_answer("q1", "Spaces")]),
                    &mut crate::sending::Reply::default()
                )
                .is_some()
        );
        drop(answered);
        harness.settle_answer_notes();
        assert_eq!(harness.feed.queued_notes(run).len(), 1);
        assert!(harness.notes_waiting(run));
        // Arko restarts, and the session keeps it.
        let restarted = remote::Feed::new(MAIN);
        restarted.keep_questions(kept);
        assert_eq!(restarted.queued_notes(run).len(), 1);
        // It goes with the next turn, once, and leaves.
        async fn deliver(harness: &mut Harness, inputs: &mut Inputs) {
            let news =
                tokio::time::timeout(Duration::from_secs(30), harness.deliver_answers(inputs))
                    .await
                    .unwrap();
            assert!(matches!(news, News::Done));
        }
        deliver(&mut harness, &mut inputs).await;
        let last = bodies.lock().unwrap().last().unwrap().clone();
        assert_eq!(last.matches("The user answered q1.").count(), 1, "{last}");
        assert!(harness.feed.queued_notes(run).is_empty());
        // The next answer is a delivery of its own, kept until its run is
        // given it.
        ask_later(&mut harness, run, "q2", "Push now?");
        assert!(
            harness
                .answer_questions(
                    answers(vec![text_answer("q2", "Not yet")]),
                    &mut crate::sending::Reply::default()
                )
                .is_some()
        );
        harness.settle_answer_notes();
        assert_eq!(harness.feed.queued_notes(run).len(), 1, "not given yet");
        deliver(&mut harness, &mut inputs).await;
        let last = bodies.lock().unwrap().last().unwrap().clone();
        for answer in ["The user answered q1.", "The user answered q2."] {
            assert_eq!(last.matches(answer).count(), 1, "{answer}\n{last}");
        }
        assert!(harness.feed.queued_notes(run).is_empty());
    }

    /// A kept note that its run was given leaves on the workflow's count,
    /// so one left in the session's file by a stop right after (the
    /// conversation may since have been compacted or handed over, and no
    /// longer hold its words) isn't posted again.
    #[tokio::test]
    async fn a_note_given_before_a_stop_is_not_given_again() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            Box::pin(async move {
                if body.contains("The user answered q1.") {
                    complete("m3", "Got it.")
                } else if body.contains("Asked q1.") {
                    complete("m2", "Asked.")
                } else {
                    tool_call(
                        "m1",
                        ASK_USER_TOOL_NAME,
                        serde_json::json!({"questions": ["Tabs or spaces?"], "wait": false}),
                    )
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let kept = temp.path().join(crate::questions::FILE);
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        harness.feed.keep_questions(kept.clone());
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Start.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        asked(&mut harness, &mut inputs).await;
        let run = harness.conversations.current_run().unwrap();
        assert!(
            harness
                .answer_questions(
                    answers(vec![text_answer("q1", "Spaces")]),
                    &mut crate::sending::Reply::default()
                )
                .is_some()
        );
        // The session's file as a stop right after the delivery leaves it.
        let before = std::fs::read(&kept).unwrap();
        let news = tokio::time::timeout(
            Duration::from_secs(30),
            harness.deliver_answers(&mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(news, News::Done));
        let posted = harness.workflow().notes().len();
        std::fs::write(&kept, before).unwrap();
        harness.feed = remote::Feed::new(MAIN);
        harness.feed.keep_questions(kept);
        assert_eq!(harness.feed.queued_notes(run).len(), 1);
        harness.settle_answer_notes();
        assert!(harness.feed.queued_notes(run).is_empty());
        assert_eq!(
            harness.workflow().notes().len(),
            posted,
            "nothing posted again"
        );
        assert!(!harness.notes_waiting(run));
    }

    /// A kept note the workflow posted, and saved, before the session
    /// recorded which note carries it is found again by its own id instead
    /// of posted twice. That holds after a restart that reads the session's
    /// file from before the post, and in the same session when the record
    /// wasn't kept (its save failed). The agent gets it once.
    #[tokio::test]
    async fn a_note_posted_before_its_record_was_saved_is_posted_once() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
        let server = ModelServer::start(Arc::new({
            let bodies = bodies.clone();
            move |_, body: String| {
                bodies.lock().unwrap().push(body.clone());
                Box::pin(async move {
                    if body.contains("The user answered q1.") {
                        complete("m3", "Got it.")
                    } else if body.contains("Asked q1.") {
                        complete("m2", "Asked.")
                    } else {
                        tool_call(
                            "m1",
                            ASK_USER_TOOL_NAME,
                            serde_json::json!({"questions": ["Tabs or spaces?"], "wait": false}),
                        )
                    }
                })
            }
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let kept = temp.path().join(crate::questions::FILE);
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        harness.feed.keep_questions(kept.clone());
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Start.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        asked(&mut harness, &mut inputs).await;
        let run = harness.conversations.current_run().unwrap();
        assert!(
            harness
                .answer_questions(
                    answers(vec![text_answer("q1", "Spaces")]),
                    &mut crate::sending::Reply::default()
                )
                .is_some()
        );
        let pending = harness.feed.queued_notes(run).remove(0);
        let (note, _) = pending.posted.unwrap();
        assert_eq!(note, pending.id, "posted under its own id");
        let posted = harness.workflow().notes().len();
        // Restarted with the file as it was before the post was recorded.
        let mut file: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&kept).unwrap()).unwrap();
        file["pending"][0].as_object_mut().unwrap().remove("posted");
        std::fs::write(&kept, file.to_string()).unwrap();
        harness.feed = remote::Feed::new(MAIN);
        harness.feed.keep_questions(kept);
        assert_eq!(harness.feed.queued_notes(run)[0].posted, None);
        harness.settle_answer_notes();
        assert_eq!(harness.workflow().notes().len(), posted);
        assert_eq!(
            harness.feed.queued_notes(run),
            std::slice::from_ref(&pending)
        );
        // The record lost in this session.
        harness.feed.note_posted(pending.id, None);
        harness.settle_answer_notes();
        assert_eq!(harness.workflow().notes().len(), posted);
        assert_eq!(harness.feed.queued_notes(run), [pending]);
        let news = tokio::time::timeout(
            Duration::from_secs(30),
            harness.deliver_answers(&mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(news, News::Done));
        let last = bodies.lock().unwrap().last().unwrap().clone();
        assert_eq!(last.matches("The user answered q1.").count(), 1, "{last}");
        assert!(harness.feed.queued_notes(run).is_empty());
    }

    /// Answers too long to send as one note settle nothing. The questions
    /// stay open, a wait gets nothing, no note is kept, and the user is
    /// told how short to make them. That holds for one long answer, a batch
    /// that is long together and a long message. A long question with a
    /// short answer goes, since the note names the question by an excerpt.
    #[tokio::test]
    async fn answers_too_long_to_send_settle_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let run = uuid::Uuid::new_v4();
        harness.feed.questions_run(Some(run));
        let max = crate::questions::MAX_ANSWER_NOTE_BYTES;
        let long = "x".repeat(max);
        let warned = |harness: &Harness, text: &str| {
            harness
                .feed
                .subscribe()
                .0
                .items
                .iter()
                .any(|item| item.kind == remote::Kind::Notice && item.text == text)
        };
        // Asked without waiting.
        ask_later(&mut harness, run, "q1", "Tabs?");
        ask_later(&mut harness, run, "q2", "Which branch?");
        assert!(
            harness
                .answer_questions(
                    answers(vec![text_answer("q1", &long)]),
                    &mut crate::sending::Reply::default()
                )
                .is_none()
        );
        assert!(warned(
            &harness,
            "Your answer is too long to send. Shorten it to 15 KB."
        ));
        // Each alone would fit.
        let half = "y".repeat(max / 2 + 100);
        assert!(
            harness
                .answer_questions(
                    answers(vec![
                        text_answer("q1", &half),
                        text_answer("q2", &half),
                        text_answer("q2", "ignored, the first counts"),
                        text_answer("q9", &half),
                    ]),
                    &mut crate::sending::Reply::default()
                )
                .is_none()
        );
        assert!(warned(
            &harness,
            "Your answers are too long to send. Shorten them to 15 KB."
        ));
        assert_eq!(harness.feed.open_questions().len(), 2);
        assert!(harness.feed.queued_notes(run).is_empty());
        let refusal = "Your message is too long to send as an answer. Shorten it to 15 KB.";
        assert_eq!(
            harness.reply_refused(&long, &["q1".into()]).as_deref(),
            Some(refusal)
        );
        assert_eq!(harness.reply_refused("Tabs.", &["q1".into()]), None);
        // A plain message, answering nothing, isn't held to it.
        assert_eq!(harness.reply_refused(&long, &[]), None);
        // Asked with a wait, so the wait gets nothing, and its question stays.
        let (answer, mut answered) = tokio::sync::oneshot::channel();
        harness.question_asked(Question {
            run,
            asked: one_question("q3", &format!("Which {} file?", "long ".repeat(4000))),
            answer: Some(crate::inputs::Answering::Text(answer)),
        });
        assert!(
            harness
                .answer_questions(
                    answers(vec![text_answer("q3", &long)]),
                    &mut crate::sending::Reply::default()
                )
                .is_none()
        );
        // At the line prompt the next line answers it, so it's held to it.
        let line = harness.line_answers();
        assert_eq!(
            harness.reply_refused(&long, &line).as_deref(),
            Some(refusal)
        );
        assert_eq!(harness.reply_refused(&long, &[]), None);
        assert!(answered.try_recv().is_err());
        assert_eq!(harness.feed.open_questions().len(), 3);
        assert!(harness.feed.queued_notes(run).is_empty());
        // Short enough, all go, the long question named by an excerpt.
        let note = harness
            .answer_questions(
                answers(vec![text_answer("q1", &half), text_answer("q3", "main.rs")]),
                &mut crate::sending::Reply::default(),
            )
            .unwrap();
        assert!(note.len() < max, "{}", note.len());
        assert!(note.contains("q3 Which long long"), "{note}");
        assert_eq!(
            answered.try_recv().unwrap(),
            crate::questions::WAIT_ANSWERED
        );
    }

    /// An answer given after the agent's question was recorded but before
    /// its wait reached the harness goes once, as the note, which the wait,
    /// once up, hears follows.
    #[tokio::test]
    async fn an_answer_before_its_wait_is_up_goes_once() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let run = uuid::Uuid::new_v4();
        harness.feed.questions_run(Some(run));
        harness
            .feed
            .record_asked(run, &one_question("q1", "Which file?"));
        assert!(
            harness
                .answer_questions(
                    answers(vec![text_answer("q1", "main.rs")]),
                    &mut crate::sending::Reply::default(),
                )
                .is_some()
        );
        let (answer, mut answered) = tokio::sync::oneshot::channel();
        harness.question_asked(Question {
            run,
            asked: one_question("q1", "Which file?"),
            answer: Some(crate::inputs::Answering::Text(answer)),
        });
        assert_eq!(
            answered.try_recv().unwrap(),
            crate::questions::WAIT_ANSWERED
        );
        let notes = harness.workflow().notes();
        assert_eq!(
            notes
                .iter()
                .filter(|posted| posted.note.text.contains("q1 Which file? main.rs"))
                .count(),
            1
        );
    }

    /// A message answers the questions attached to it and no others. One
    /// asked after they were attached stays open, waited for or not.
    /// Without questions attached, it answers none, also while the agent
    /// waits. At the line prompt, a line answers only those the agent waits
    /// for, not one asked without waiting.
    #[tokio::test]
    async fn a_message_answers_only_the_questions_attached() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let run = uuid::Uuid::new_v4();
        harness.feed.questions_run(Some(run));
        let open = |harness: &Harness| {
            harness
                .feed
                .open_questions()
                .into_iter()
                .map(|question| question.id)
                .collect::<Vec<_>>()
        };
        ask_later(&mut harness, run, "q1", "Tabs or spaces?");
        // Asked after q1 was attached.
        ask_later(&mut harness, run, "q2", "Push now?");
        assert_eq!(
            harness
                .reply_text("Spaces.", &["q1".into()])
                .text()
                .as_deref(),
            Some("(This message answers q1.)\nSpaces.\n\n(Still open: q2.)")
        );
        assert_eq!(open(&harness), ["q2"]);
        // Waited for, and asked after q2 was attached.
        let (answer, mut answered) = tokio::sync::oneshot::channel();
        harness.question_asked(Question {
            run,
            asked: one_question("q3", "Which branch?"),
            answer: Some(crate::inputs::Answering::Text(answer)),
        });
        let crate::asking::Replied::Noted { text, not_posted } =
            harness.reply_text("Not yet.", &["q2".into()])
        else {
            panic!("kept as the questions' note");
        };
        assert_eq!(not_posted, None);
        assert!(text.starts_with("(This message answers q2.)"), "{text}");
        assert!(answered.try_recv().is_err());
        assert_eq!(open(&harness), ["q3"]);
        // Nothing attached, so none, though the agent waits.
        ask_later(&mut harness, run, "q4", "Squash the commits?");
        assert_eq!(
            harness.reply_text("Hold on.", &[]).text().as_deref(),
            Some("Hold on.\n\n(Still open: q3 and q4.)")
        );
        assert!(answered.try_recv().is_err());
        assert_eq!(open(&harness), ["q3", "q4"]);
        // A line from the message box answers none either.
        harness.output.to_feed(harness.feed.clone());
        assert!(harness.line_answers().is_empty());
        harness.output.detach();
        // The line prompt's line answers the question waited for, not q4.
        let line = harness.line_answers();
        assert_eq!(line, ["q3"]);
        assert_eq!(harness.reply_text("main", &line).text(), None);
        assert_eq!(
            answered.try_recv().unwrap(),
            crate::questions::WAIT_ANSWERED
        );
        assert_eq!(open(&harness), ["q4"]);
    }

    /// Claude Code waits for an answer only once the turn that asked ends,
    /// and a note can bring the answer while that turn goes on. A wait that
    /// comes after the agent read its answer promises no note. It says the
    /// answer reached the agent already, whether or not the session still
    /// keeps the note (the turn that read it may not have ended), and with a
    /// question still open, it waits for that one alone. Before the agent
    /// reads the note, the wait hears that the note follows.
    #[tokio::test]
    async fn a_wait_after_its_answer_was_read_promises_no_note() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            Box::pin(async move {
                if body.contains("The user answered q1.") {
                    complete("m3", "Got it.")
                } else if body.contains("Asked q1 and q2.") {
                    complete("m2", "Asked.")
                } else {
                    tool_call(
                        "m1",
                        ASK_USER_TOOL_NAME,
                        serde_json::json!({"questions": ["Tabs or spaces?", "Push now?"], "wait": false}),
                    )
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let kept = temp.path().join(crate::questions::FILE);
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        harness.feed.keep_questions(kept.clone());
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Start.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        asked(&mut harness, &mut inputs).await;
        let run = harness.conversations.current_run().unwrap();
        let wait = |harness: &mut Harness, ids: &[&str]| {
            let (answer, answered) = tokio::sync::oneshot::channel();
            let asked = [("q1", "Tabs or spaces?"), ("q2", "Push now?")]
                .into_iter()
                .filter(|(id, _)| ids.contains(id))
                .flat_map(|(id, text)| one_question(id, text))
                .collect();
            harness.question_asked(Question {
                run,
                asked,
                answer: Some(crate::inputs::Answering::Text(answer)),
            });
            answered
        };
        assert!(
            harness
                .answer_questions(
                    answers(vec![text_answer("q1", "Spaces")]),
                    &mut crate::sending::Reply::default()
                )
                .is_some()
        );
        let mut answered = wait(&mut harness, &["q1"]);
        assert_eq!(
            answered.try_recv().unwrap(),
            crate::questions::WAIT_ANSWERED,
            "the note hasn't been read"
        );
        // The note reaches the agent in a turn. The session's file from
        // before that turn ended still keeps it.
        let before = std::fs::read(&kept).unwrap();
        let news = tokio::time::timeout(
            Duration::from_secs(30),
            harness.deliver_answers(&mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(news, News::Done));
        assert_eq!(summary(&harness), "Got it.");
        let posted = harness.workflow().notes().len();
        let read = "The user's reply to q1 reached you earlier, in a note you've already read. There's nothing new.";
        let mut answered = wait(&mut harness, &["q1"]);
        assert_eq!(answered.try_recv().unwrap(), read);
        std::fs::write(&kept, before).unwrap();
        harness.feed = remote::Feed::new(MAIN);
        harness.feed.keep_questions(kept);
        assert_eq!(harness.feed.queued_notes(run).len(), 1);
        let mut answered = wait(&mut harness, &["q1"]);
        assert_eq!(answered.try_recv().unwrap(), read);
        assert!(harness.waiting.is_empty());
        assert_eq!(harness.workflow().notes().len(), posted, "nothing posted");
        // q2 is still open, so the wait is for q2 alone, and its note follows.
        let mut answered = wait(&mut harness, &["q1", "q2"]);
        assert!(answered.try_recv().is_err());
        assert_eq!(harness.waiting.len(), 1);
        assert_eq!(harness.waiting[0].ids, ["q2"]);
        assert!(
            harness
                .answer_questions(
                    answers(vec![text_answer("q2", "Not yet")]),
                    &mut crate::sending::Reply::default()
                )
                .is_some()
        );
        assert_eq!(
            answered.try_recv().unwrap(),
            crate::questions::WAIT_ANSWERED
        );
        assert!(harness.notes_waiting(run));
    }

    /// Two messages typed during a turn, each answering a question, reach
    /// the agent once each, as their notes, and queue no turns of their
    /// own.
    #[tokio::test]
    async fn two_messages_that_answer_questions_reach_the_agent_once_each() {
        use crate::mock_model::{ModelServer, complete};
        let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
        let server = ModelServer::start(Arc::new({
            let bodies = bodies.clone();
            move |_, body: String| {
                bodies.lock().unwrap().push(body.clone());
                Box::pin(async move {
                    if body.contains("(This message answers q1.)") {
                        complete("m3", "Used both.")
                    } else if body.contains("Second.") {
                        tokio::time::sleep(Duration::from_millis(400)).await;
                        complete("m2", "Two.")
                    } else {
                        complete("m1", "One.")
                    }
                })
            }
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        // Without a terminal, what is typed during a turn waits for its own.
        let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), false);
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("First.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        let run = harness.conversations.current_run().unwrap();
        harness
            .feed
            .ask(run, &one_question("q1", "Tabs or spaces?"), false);
        harness
            .feed
            .ask(run, &one_question("q2", "Push now?"), false);
        let feed = harness.feed.clone();
        let typing = tokio::spawn(async move {
            while !feed.activity().working {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            for (text, id) in [("Spaces, please.", "q1"), ("Not yet.", "q2")] {
                sender
                    .send(Input::Message(crate::ui::Message {
                        text: text.into(),
                        answers: vec![id.into()],
                        ..Default::default()
                    }))
                    .unwrap();
            }
            sender
        });
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Second.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Used both.");
        let last = bodies.lock().unwrap().last().unwrap().clone();
        for label in ["(This message answers q1.)", "(This message answers q2.)"] {
            assert_eq!(last.matches(label).count(), 1, "{label}\n{last}");
        }
        assert_eq!(bodies.lock().unwrap().len(), 3, "no turn of their own");
        assert!(harness.feed.queued_notes(run).is_empty());
        drop(typing.await.unwrap());
    }

    /// A submission answers only the current conversation's questions.
    /// One sent before a /new or a /resume, about another conversation's
    /// questions, is dropped, even while the current conversation has a
    /// question open.
    #[tokio::test]
    async fn answers_go_only_to_the_current_conversations_questions() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        let (first, second) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        ask_later(&mut harness, first, "q1", "Tabs?");
        harness.feed.questions_run(Some(second));
        ask_later(&mut harness, second, "q2", "Which branch?");
        assert!(
            harness
                .answer_questions(
                    answers(vec![text_answer("q1", "Tabs")]),
                    &mut crate::sending::Reply::default()
                )
                .is_none()
        );
        assert!(harness.feed.queued_notes(first).is_empty());
        assert!(harness.feed.queued_notes(second).is_empty());
        // After /new, nothing is the current conversation's.
        harness.feed.questions_run(None);
        assert!(
            harness
                .answer_questions(
                    answers(vec![text_answer("q2", "main")]),
                    &mut crate::sending::Reply::default()
                )
                .is_none()
        );
        // Back in the first, its question is answered.
        harness.feed.questions_run(Some(first));
        let note = harness
            .answer_questions(
                answers(vec![text_answer("q1", "Tabs")]),
                &mut crate::sending::Reply::default(),
            )
            .unwrap();
        assert_eq!(note, "The user answered q1.\nq1 Tabs? Tabs");
        assert!(harness.feed.queued_notes(second).is_empty());
    }

    /// A session whose question file is missing or older than the count it
    /// keeps numbers its next questions after those its tasks asked.
    #[tokio::test]
    async fn a_session_without_its_count_counts_its_tasks_questions() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            Box::pin(async move {
                if body.contains("Asked q1 and q2.") {
                    complete("m2", "Asked.")
                } else {
                    tool_call(
                        "m1",
                        ASK_USER_TOOL_NAME,
                        serde_json::json!({"questions": ["Tabs?", "Push now?"], "wait": false}),
                    )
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
        // A feed that read an older file, without the count.
        let older = temp.path().join("older.json");
        std::fs::write(&older, r#"{"questions": []}"#).unwrap();
        harness.feed = remote::Feed::new(MAIN);
        harness.feed.keep_questions(older);
        assert!(harness.feed.questions_need_count());
        harness.count_questions();
        assert!(!harness.feed.questions_need_count());
        assert_eq!(harness.feed.reserve_question_numbers(1), 3);
    }

    /// A request whose tool stops waiting (its turn stopped) leaves the
    /// tray, and a session that opens again has none. Its tool, run again,
    /// asks anew.
    #[tokio::test]
    async fn a_request_leaves_the_tray_when_its_tool_stops_waiting() {
        let temp = tempfile::tempdir().unwrap();
        let kept = temp.path().join(crate::questions::FILE);
        let run = uuid::Uuid::new_v4();
        {
            let (harness, _inputs, _sender) =
                harness(&temp.path().join("one"), LLMClient::new(), true);
            harness.feed.keep_questions(kept.clone());
            let waiting = ask_approval(&harness, run, "reviewer");
            assert_eq!(harness.feed.approvals().len(), 1);
            assert!(harness.feed.open_questions().is_empty(), "not a question");
            drop(waiting);
            assert!(harness.feed.approvals().is_empty());
            let _left = ask_approval(&harness, run, "tester");
        }
        let (harness, _inputs, _sender) = harness(&temp.path().join("two"), LLMClient::new(), true);
        harness.feed.keep_questions(kept);
        harness.feed.questions_run(Some(run));
        assert!(harness.feed.approvals().is_empty());
        assert!(harness.feed.questions().is_empty());
    }

    /// Question ids go on across the session's conversations. A new
    /// conversation's questions are numbered after the last one's.
    #[tokio::test]
    async fn question_ids_are_unique_in_the_session() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            Box::pin(async move {
                if body.contains("Asked q3.") {
                    complete("m4", "Asked again.")
                } else if body.contains("Asked q1 and q2.") {
                    complete("m2", "Asked.")
                } else if body.contains("Second.") {
                    tool_call(
                        "m3",
                        ASK_USER_TOOL_NAME,
                        serde_json::json!({"questions": ["Which branch?"], "wait": false}),
                    )
                } else {
                    tool_call(
                        "m1",
                        ASK_USER_TOOL_NAME,
                        serde_json::json!({"questions": ["Tabs?", "Push now?"], "wait": false}),
                    )
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("First.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Asked.");
        harness.new_conversation();
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Second.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Asked again.");
    }

    /// An OpenAI organization that isn't verified for reasoning summaries
    /// refuses them. The request goes again without them and the turn goes
    /// on. The session says so once, no later request asks for them, and
    /// the main agent's saved configuration asks for none either.
    #[tokio::test]
    async fn refused_reasoning_summaries_are_dropped_with_one_notice() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
        let server = ModelServer::start(Arc::new({
            let bodies = bodies.clone();
            move |_, body: String| {
                bodies.lock().unwrap().push(body.clone());
                Box::pin(async move {
                    if body.contains(r#""summary":"auto""#) {
                        let error = serde_json::json!({"error": {
                            "message": "Your organization must be verified to generate reasoning summaries. Please go to: https://platform.openai.com/settings/organization/general and click on Verify Organization.",
                            "type": "invalid_request_error",
                            "param": "reasoning.summary",
                            "code": "unsupported_value",
                        }})
                        .to_string();
                        format!(
                            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{error}",
                            error.len()
                        )
                    } else if body.contains("Second.") {
                        complete("m3", "Again.")
                    } else if body.contains("call_m1") {
                        complete("m2", "Listed.")
                    } else {
                        tool_call("m1", "list_files", serde_json::json!({"directory": "."}))
                    }
                })
            }
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        for (message, reply) in [("First.", "Listed."), ("Second.", "Again.")] {
            let end = tokio::time::timeout(
                Duration::from_secs(30),
                harness.turn(Prompt::User(message.into()), &mut inputs),
            )
            .await
            .unwrap();
            assert!(matches!(end, TurnEnd::Answered), "{message}");
            assert_eq!(summary(&harness), reply);
        }
        harness.flush_printer().await;
        let bodies = bodies.lock().unwrap().clone();
        let asked = bodies
            .iter()
            .filter(|body| body.contains(r#""summary":"auto""#))
            .count();
        assert_eq!((asked, bodies.len()), (1, 4), "{bodies:#?}");
        let told = shown(&harness.feed)
            .into_iter()
            .filter(|(kind, text, _)| kind == "notice" && text == providers::THINKING_REFUSED)
            .count();
        assert_eq!(told, 1);
        let Conversation::Answered(result) = &harness.conversation else {
            unreachable!()
        };
        let generation = &result
            .task()
            .unwrap()
            .agent_config
            .llm_config
            .generation_config;
        assert!(
            matches!(
                generation.reasoning,
                Some(arko_ai::ReasoningConfig::OpenAI {
                    include_summaries: false,
                    ..
                })
            ),
            "{:?}",
            generation.reasoning
        );
    }

    /// What the user types while the agent makes its last request comes
    /// too late for the turn. Once the agent replies, a new turn takes it
    /// to the agent (once), as the workers' news starts one, and the agent
    /// answers it. No notice says so, since that turn starts at once.
    #[tokio::test]
    async fn what_the_agent_finished_before_reading_starts_a_turn() {
        use crate::mock_model::{ModelServer, complete};
        let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
        let release = Arc::new(tokio::sync::Notify::new());
        let server = ModelServer::start(Arc::new({
            let (bodies, hold) = (bodies.clone(), release.clone());
            move |_, body: String| {
                bodies.lock().unwrap().push(body.clone());
                let hold = hold.clone();
                Box::pin(async move {
                    if body.contains("Also count the directories.") {
                        complete("m2", "And 2 directories.")
                    } else {
                        hold.notified().await;
                        complete("m1", "3 files.")
                    }
                })
            }
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), true);
        let feed = harness.feed.clone();
        let typing = tokio::spawn(async move {
            until(|| feed.activity().working).await;
            sender
                .send(Input::Line("Also count the directories.".into()))
                .unwrap();
            until(|| has(&feed, "user", "Also count the directories.", "note")).await;
            let items = feed.subscribe().0.items;
            assert!(
                items
                    .iter()
                    .any(|item| item.text == "Also count the directories." && item.pending),
                "{items:#?}"
            );
            release.notify_one();
            sender
        });
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Count the files.".into()), &mut inputs),
        )
        .await
        .unwrap();
        let _sender = typing.await.unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "And 2 directories.");
        assert!(harness.unread.is_empty());
        let bodies = bodies.lock().unwrap().clone();
        assert_eq!(bodies.len(), 2, "{bodies:#?}");
        assert!(
            bodies[1].contains("What I typed during your last turn"),
            "{}",
            bodies[1]
        );
        assert_eq!(
            bodies[1].matches("Also count the directories.").count(),
            1,
            "{}",
            bodies[1]
        );
        let shown = shown(&harness.feed);
        let said = |text: &str| {
            shown
                .iter()
                .any(|(kind, shown, _)| kind == "notice" && shown.contains(text))
        };
        // No notice tells of it. The turn that takes it shows it.
        assert!(!said("typed"), "{shown:#?}");
        let replies: Vec<&str> = shown
            .iter()
            .filter(|(kind, _, _)| kind == "reply")
            .map(|(_, text, _)| text.as_str())
            .collect();
        assert_eq!(replies, ["3 files.", "And 2 directories."]);
        // The line waited, pending, until the turn that took it began, and
        // shows there.
        let items = harness.feed.subscribe().0.items;
        let at = |text: &str| items.iter().position(|item| item.text == text).unwrap();
        let note = &items[at("Also count the directories.")];
        assert!(!note.pending && note.delivery == Some(Delivery::Note));
        assert!(at("3 files.") < at("Also count the directories."));
        assert!(at("Also count the directories.") < at("And 2 directories."));
        assert_eq!(note.turn, items[at("And 2 directories.")].turn);
    }

    #[test]
    fn remote_takes_an_optional_address_and_not_with_a_prompt() {
        let parse = |args: &[&str]| Args::try_parse_from(args).map(|args| args.remote);
        assert_eq!(parse(&["arko"]).unwrap(), None);
        assert_eq!(
            parse(&["arko", "--remote"]).unwrap().as_deref(),
            Some("127.0.0.1")
        );
        assert_eq!(
            parse(&["arko", "--remote", "0.0.0.0:8765"])
                .unwrap()
                .as_deref(),
            Some("0.0.0.0:8765")
        );
        assert!(parse(&["arko", "-p", "hi", "--remote"]).is_err());
        assert!(command("/remote off").is_some() && command("/remotely").is_none());
    }

    /// The session's status says where its web page is served, with its
    /// links, while it is. The full-screen view's QR code and an app read it
    /// there.
    #[tokio::test]
    async fn the_status_has_the_web_page_while_it_is_served() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        assert_eq!(remote::Meter::read(harness.gauges.as_ref()).page, None);
        harness
            .start_remote(remote::Bind {
                ip: std::net::Ipv4Addr::LOCALHOST.into(),
                port: Some(0),
            })
            .await;
        let addr = harness.remote.as_ref().expect("the page is on").addr();
        let page = remote::Meter::read(harness.gauges.as_ref()).page.unwrap();
        assert_eq!(page.addr, addr);
        assert!(
            page.links[0]
                .url
                .starts_with(&format!("http://{addr}/#key=")),
            "{page:?}"
        );
        harness.stop_remote().await;
        assert_eq!(remote::Meter::read(harness.gauges.as_ref()).page, None);
    }

    /// Serves `harness`'s web page on a free port and returns an HTTP client,
    /// the page's address and a session cookie.
    async fn web(harness: &mut Harness) -> (reqwest::Client, String, String) {
        harness
            .start_remote(remote::Bind {
                ip: std::net::Ipv4Addr::LOCALHOST.into(),
                port: Some(0),
            })
            .await;
        let addr = harness.remote.as_ref().expect("the page is on").addr();
        let code = harness.gauges.pairing.code();
        let http = arko_ai::http_client();
        let base = format!("http://{addr}");
        let response = http
            .post(format!("{base}/api/session"))
            .body(serde_json::json!({ "key": code }).to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 202);
        let cookie = response.headers()["set-cookie"].to_str().unwrap();
        let cookie = cookie.split(';').next().unwrap().to_string();
        // The user lets the device in.
        let pairing = &harness.gauges.pairing;
        let request = pairing.requests().pop().expect("the device waits");
        pairing.answer(request.id, true).unwrap();
        (http, base, cookie)
    }

    /// The line prompt says each device that asks to open the web page as it
    /// asks, with how to answer. A full-screen view or an app shows them from
    /// the status instead.
    #[tokio::test]
    async fn the_line_prompt_says_which_devices_ask() {
        struct Printed(Arc<std::sync::Mutex<Vec<String>>>);
        impl ui::Printer for Printed {
            fn print(&mut self, text: String) -> Result<(), ()> {
                self.0
                    .lock()
                    .unwrap()
                    .extend(text.lines().map(str::to_string));
                Ok(())
            }
        }
        let lines: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let output = Arc::new(Output::new(Some(Box::new(Printed(lines.clone()))), false));
        let pairing = Arc::new(remote::Pairing::default());
        let follower = follow_devices(pairing.clone(), output.clone());
        let lan: std::net::IpAddr = "192.168.1.23".parse().unwrap();
        let printed = |count: usize| {
            let lines = lines.clone();
            async move {
                tokio::time::timeout(Duration::from_secs(5), async {
                    while lines.lock().unwrap().len() < count {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("the line prompt says it");
                lines.lock().unwrap().clone()
            }
        };
        let iphone = "Mozilla/5.0 (iPhone; CPU iPhone OS 19_1 like Mac OS X) Safari/604.1";
        let ask = |hash: &str, agent: &str| {
            let now = std::time::Instant::now();
            let code = pairing.code();
            pairing.admit(&code, hash.repeat(64), agent, lan, now);
        };
        ask("a", iphone);
        assert_eq!(
            printed(1).await,
            [
                "Safari on iPhone (192.168.1.23) asks to open the web page. /remote allow lets it in, and /remote deny turns it away."
            ]
        );
        // A second device lists both.
        ask("b", "curl/8.5.0");
        let lines = printed(4).await;
        assert_eq!(
            lines[1..],
            [
                "2 devices ask to open the web page. /remote allow N lets one in, and /remote deny N turns it away.",
                "  1  Safari on iPhone (192.168.1.23)",
                "  2  curl (192.168.1.23)",
            ]
        );
        follower.abort();
    }

    /// The page's history, as (kind, text, delivery).
    fn shown(feed: &remote::Feed) -> Vec<(String, String, String)> {
        feed.subscribe()
            .0
            .items
            .iter()
            .map(|item| {
                let item = serde_json::to_value(item).unwrap();
                let text = |name: &str| item[name].as_str().unwrap_or_default().to_string();
                (text("kind"), text("text"), text("delivery"))
            })
            .collect()
    }

    fn has(feed: &remote::Feed, kind: &str, text: &str, delivery: &str) -> bool {
        shown(feed)
            .iter()
            .any(|item| item == &(kind.to_string(), text.to_string(), delivery.to_string()))
    }

    async fn until(condition: impl Fn() -> bool) {
        tokio::time::timeout(Duration::from_secs(20), async {
            while !condition() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("in time");
    }

    /// The lines printed at the line prompt (or as progress, with -p).
    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<String>>>);

    impl crate::ui::Printer for Lines {
        fn print(&mut self, text: String) -> Result<(), ()> {
            let mut lines = self.0.lock().unwrap();
            lines.extend(text.lines().map(str::to_string));
            Ok(())
        }
    }

    impl Lines {
        /// How many printed lines are `text`.
        fn count(&self, text: &str) -> usize {
            self.0
                .lock()
                .unwrap()
                .iter()
                .filter(|line| line.trim() == text)
                .count()
        }
    }

    /// Prints `harness`'s output to `Lines` from now on, at the line prompt,
    /// or (`one_shot`) as -p does, the progress there and the answer to
    /// standard output. Its workflow is opened again with it.
    fn recording(harness: &mut Harness, one_shot: bool) -> Lines {
        let lines = Lines::default();
        harness.output = Arc::new(Output::new(Some(Box::new(lines.clone())), one_shot));
        harness.open(false).unwrap();
        lines
    }

    /// The agent's question shows on the page, and the answer sent from
    /// it reaches the agent, and the page's history has the turn.
    #[tokio::test]
    async fn the_web_page_answers_the_agents_question() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            Box::pin(async move {
                if body.contains("Two spaces, please.") {
                    complete("m2", "Indented with two spaces.")
                } else {
                    tool_call(
                        "m1",
                        ASK_USER_TOOL_NAME,
                        serde_json::json!({"questions": "Tabs or spaces?", "wait": true}),
                    )
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        let (http, base, cookie) = web(&mut harness).await;
        let feed = harness.feed.clone();
        let answering = tokio::spawn(async move {
            until(|| feed.activity().question.is_some()).await;
            let question = feed.activity().question.unwrap();
            assert_eq!(question.text, "Tabs or spaces?");
            let response = http
                .post(format!("{base}/api/answer"))
                .header("cookie", cookie)
                .body(
                    serde_json::json!({"question": question.id, "text": "Two spaces, please."})
                        .to_string(),
                )
                .send()
                .await
                .unwrap();
            assert_eq!(response.status(), 200);
            let verdict: crate::Verdict = response.json().await.unwrap();
            assert!(matches!(
                verdict,
                crate::Verdict::Accepted {
                    delivery: Delivery::Answer,
                    ..
                }
            ));
        });
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Indent the file.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Indented with two spaces.");
        answering.await.unwrap();
        let feed = &harness.feed;
        // The card is one line, and its record says what became of it.
        assert!(has(feed, "question", "Arko asked a question", ""));
        assert_eq!(
            feed.questions()[0].state,
            crate::questions::QuestionState::AnsweredInMessage
        );
        assert!(has(feed, "user", "Two spaces, please.", "answer"));
        assert!(has(feed, "reply", "Indented with two spaces.", ""));
        assert_eq!(shown(feed).last().unwrap().0, "turn");
        assert!(!feed.activity().working && feed.activity().question.is_none());
        harness.stop_remote().await;
    }

    /// A message sent from the page while the agent works reaches it as a
    /// note. When the agent is idle, it comes in as typed lines do. The
    /// agent's calls show on the page.
    #[tokio::test]
    async fn a_message_from_the_web_page_is_a_note_while_the_agent_works() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let release = Arc::new(tokio::sync::Notify::new());
        let hold = release.clone();
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            let hold = hold.clone();
            Box::pin(async move {
                if body.contains("Also count the directories.") {
                    complete("m2", "3 files, 2 directories.")
                } else if body.contains("Count the files.") {
                    hold.notified().await;
                    tool_call("m1", crew::LIST_AGENTS, serde_json::json!({}))
                } else {
                    complete("m3", "Nothing to count.")
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
        let (http, base, cookie) = web(&mut harness).await;
        let post = {
            let (http, base, cookie) = (http.clone(), base.clone(), cookie.clone());
            move |text: &'static str| {
                let (http, base, cookie) = (http.clone(), base.clone(), cookie.clone());
                async move {
                    let response = http
                        .post(format!("{base}/api/message"))
                        .header("cookie", cookie)
                        .body(serde_json::json!({ "text": text }).to_string())
                        .send()
                        .await
                        .unwrap();
                    assert_eq!(response.status(), 200);
                    response.json::<crate::Verdict>().await.unwrap()
                }
            }
        };
        let feed = harness.feed.clone();
        let sending = tokio::spawn({
            let post = post.clone();
            async move {
                until(|| feed.activity().working).await;
                let verdict = post("Also count the directories.").await;
                assert!(
                    matches!(
                        verdict,
                        crate::Verdict::Accepted {
                            delivery: Delivery::Note,
                            item: Some(_),
                            ..
                        }
                    ),
                    "{verdict:?}"
                );
                until(|| has(&feed, "user", "Also count the directories.", "note")).await;
                release.notify_one();
            }
        });
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Count the files.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "3 files, 2 directories.");
        sending.await.unwrap();
        assert!(has(&harness.feed, "call", "list workers", ""));

        // Sent while no one reads, it waits for its verdict.
        let thanks = tokio::spawn(post("Thanks."));
        let (message, mut reply) = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let (Event::Remote(action), reply) = inputs.next_event(true).await {
                    break (action, reply);
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(message, Action::message("Thanks."));
        reply.accept(Delivery::Turn, None);
        assert_eq!(
            thanks.await.unwrap(),
            crate::Verdict::accepted(Delivery::Turn, None)
        );
        harness.stop_remote().await;
    }

    /// A line typed as a command that isn't one is said, not given to a
    /// working agent as a note. A space before its slash sends it.
    #[tokio::test]
    async fn a_mistyped_command_is_said_and_not_sent_as_a_note() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let release = Arc::new(tokio::sync::Notify::new());
        let hold = release.clone();
        let asked: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = asked.clone();
        // The first request waits for the lines, and the next has the note.
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            let hold = hold.clone();
            let first = {
                let mut asked = lock(&seen);
                asked.push(body);
                asked.len() == 1
            };
            Box::pin(async move {
                if first {
                    hold.notified().await;
                    tool_call("m1", crew::LIST_AGENTS, serde_json::json!({}))
                } else {
                    complete("m2", "Done.")
                }
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, sender) = harness(temp.path(), server.client(), true);
        let feed = harness.feed.clone();
        let typing = tokio::spawn(async move {
            until(|| feed.activity().working).await;
            sender.send(Input::Line("/quiet".into())).unwrap();
            let said = "/quiet isn't a command. Start with a space to send it as a message.";
            until(|| has(&feed, "notice", said, "")).await;
            sender.send(Input::Line(" /quiet".into())).unwrap();
            until(|| has(&feed, "user", "/quiet", "note")).await;
            release.notify_one();
            sender
        });
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Count the files.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        drop(typing.await.unwrap());
        let notes = shown(&harness.feed)
            .into_iter()
            .filter(|(kind, _, delivery)| kind == "user" && delivery == "note")
            .count();
        assert_eq!(notes, 1);
        assert!(lock(&asked).last().unwrap().contains("/quiet"));
    }

    /// A command's warning (or error) reaches the feed with its level, so
    /// the clients show it in its colour, and its other lines stay plain.
    #[tokio::test]
    async fn a_commands_warnings_keep_their_level_in_the_feed() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
        harness.mirrored(|harness| {
            let out = harness.output.clone();
            out.line("All is well.");
            out.line(&out.warn("1 worker is running: /exit again stops it."));
            out.line(&out.error("The server didn't start."));
        });
        let (snapshot, _) = harness.feed.subscribe();
        let outputs: Vec<(String, Option<Level>)> = snapshot
            .items
            .iter()
            .filter(|item| item.kind == remote::Kind::Output)
            .map(|item| (item.text.clone(), item.level))
            .collect();
        assert_eq!(
            outputs,
            [
                ("All is well.".to_string(), None),
                (
                    "1 worker is running: /exit again stops it.".to_string(),
                    Some(Level::Warn)
                ),
                ("The server didn't start.".to_string(), Some(Level::Error)),
            ]
        );
    }

    /// Commands sent from the page run, and their output shows on it, and the
    /// page can't quit Arko.
    #[tokio::test]
    async fn commands_from_the_web_page_show_their_output_there() {
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, sender) = harness(temp.path(), LLMClient::new(), true);
        let printed = recording(&mut harness, false);
        let actions = harness.remote_actions.clone();
        let feed = harness.feed.clone();
        let typing = async move {
            actions.send(Action::message("/exit")).unwrap();
            actions.send(Action::message("/workers")).unwrap();
            until(|| shown(&feed).iter().any(|item| item.0 == "output")).await;
            sender.send(Input::Eof).unwrap();
        };
        let (_, ()) = tokio::time::timeout(
            Duration::from_secs(20),
            futures_util::future::join(harness.repl(&mut inputs), typing),
        )
        .await
        .unwrap();
        let shown = shown(&harness.feed);
        assert!(
            shown
                .iter()
                .any(|item| item.0 == "notice"
                    && item.1.contains("/exit works only at the terminal.")),
            "{shown:?}"
        );
        assert!(has(&harness.feed, "user", "/workers", "command"));
        assert!(has(
            &harness.feed,
            "output",
            "No workers yet. The agent starts them as it needs them.",
            ""
        ));
        assert_eq!(
            printed.count(&glyphs::render(&format!("web {}/workers", ui::PROMPT))),
            1
        );
    }

    /// Puts `harness` on the models `main` and `worker` with `setup`, with
    /// Arko's shell and terminal tools (agents in Claude Code are offered
    /// the tools registered for them, and only those). Returns the
    /// terminal managers, to shut down after.
    fn on_models(
        harness: &mut Harness,
        main: &ModelSettings,
        worker: &ModelSettings,
        setup: &providers::Setup,
    ) -> Managers {
        let shell = Shell::detect(WindowsShell::Cmd);
        let managers = Managers::open(&harness.session, &shell).unwrap();
        harness.tools = managers.tools(&shell, harness.handover.runs());
        harness.background = managers.background.clone();
        harness.outside = Arc::new(outside::Outside::new(
            harness.settings.allow_outside_workspace,
            managers.list(),
            harness.settings.workspace.clone(),
        ));
        let agent_settings = AgentSettings {
            providers: setup,
            max_workers: NO_LIMIT,
            ..AgentSettings::for_test(main, worker)
        };
        harness.main_config = agents::main_config(&agent_settings).unwrap();
        harness.worker_config = agents::worker_config(&agent_settings).unwrap();
        harness.settings.main = main.clone();
        harness.settings.worker = worker.clone();
        harness.providers = setup.clone();
        harness.open(false).unwrap();
        harness.start_new_workers();
        managers
    }

    /// Claude Code settings that run arko's scripted stand-in for the
    /// `claude` CLI (a copy of arko_agents' test fixture), with its script,
    /// log and state in `fake`.
    fn fake_claude_code(fake: &Path) -> providers::Setup {
        let mut setup = providers::Setup::new(None);
        let python = std::env::var("ARKO_TEST_PYTHON")
            .unwrap_or_else(|_| if cfg!(windows) { "python" } else { "python3" }.into());
        setup.claude_code.cli_path = Some(python.into());
        setup.claude_code.cli_args = vec![
            concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/fake_claude_agent.py"
            )
            .into(),
        ];
        for (name, file) in [
            ("FAKE_CLAUDE_SCRIPT", "script.json"),
            ("FAKE_CLAUDE_LOG", "log.jsonl"),
            ("FAKE_CLAUDE_STATE", "state"),
        ] {
            setup
                .claude_code
                .env
                .insert(name.into(), fake.join(file).display().to_string());
        }
        setup
    }

    /// The fake CLI's log, and the arguments it was started with.
    fn fake_log(fake: &Path) -> (Vec<serde_json::Value>, Vec<String>) {
        let log: Vec<serde_json::Value> = std::fs::read_to_string(fake.join("log.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let argv = serde_json::from_value(
            log.iter().find(|entry| entry["event"] == "argv").unwrap()["argv"].clone(),
        )
        .unwrap();
        (log, argv)
    }

    /// The argument after `flag`.
    fn after(argv: &[String], flag: &str) -> Option<String> {
        argv.iter()
            .position(|arg| arg == flag)
            .map(|index| argv[index + 1].clone())
    }

    /// A turn on a model on OpenRouter. Arko sends OpenRouter's own
    /// reasoning, the 1-hour cache on a Claude slug, and its tools, and the
    /// cost is what OpenRouter reports.
    #[tokio::test]
    async fn a_turn_on_openrouter_sends_its_settings_and_counts_its_cost() {
        use crate::mock_model::{ModelServer, openrouter_tool_call};
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = bodies.clone();
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            seen.lock().unwrap().push(body);
            Box::pin(async move {
                openrouter_tool_call(
                    "1",
                    "complete_task",
                    serde_json::json!({"summary": "Done on OpenRouter."}),
                    0.0125,
                )
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) =
            harness(temp.path(), server.openrouter_client(), false);
        let model = ModelSettings {
            model: "openrouter:anthropic/claude-opus-5.5".into(),
            effort: Effort::Xhigh,
            fast: false,
            cache_1h: true,
            handover_at: Some(500_000),
        };
        let managers = on_models(&mut harness, &model, &model, &providers::Setup::new(None));
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Do it.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Done on OpenRouter.");
        let body: serde_json::Value = serde_json::from_str(&bodies.lock().unwrap()[0]).unwrap();
        assert_eq!(body["model"], "anthropic/claude-opus-5.5");
        assert_eq!(body["reasoning"]["effort"], "xhigh");
        assert_eq!(body["cache_control"]["ttl"], "1h");
        let tools: Vec<&str> = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["function"]["name"].as_str().unwrap())
            .collect();
        assert!(tools.contains(&"shell"), "{tools:?}");
        assert!(
            (harness.spent() - 0.0125).abs() < 1e-9,
            "{}",
            harness.spent()
        );
        harness.crew.as_ref().unwrap().shutdown().await;
        managers.shutdown().await;
    }

    /// A turn on a Gemini model. Arko sends its thinking level (xhigh
    /// effort thinks high) and its tools, and the cost is priced from the
    /// registry.
    #[tokio::test]
    async fn a_turn_on_gemini_sends_its_thinking_level_and_counts_its_cost() {
        use crate::mock_model::{ModelServer, gemini_tool_call};
        let bodies = Arc::new(Mutex::new(Vec::new()));
        let seen = bodies.clone();
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            seen.lock().unwrap().push(body);
            Box::pin(async move {
                gemini_tool_call(
                    "1",
                    "complete_task",
                    serde_json::json!({"summary": "Done on Gemini."}),
                )
            })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) =
            harness(temp.path(), server.gemini_client(), false);
        let model = ModelSettings {
            model: "gemini-3.1-pro-preview".into(),
            effort: Effort::Xhigh,
            fast: false,
            cache_1h: false,
            handover_at: Some(200_000),
        };
        let managers = on_models(&mut harness, &model, &model, &providers::Setup::new(None));
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Do it.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Done on Gemini.");
        let body: serde_json::Value = serde_json::from_str(&bodies.lock().unwrap()[0]).unwrap();
        assert_eq!(body["model"], "gemini-3.1-pro-preview");
        assert_eq!(
            body["generation_config"]["thinking_level"], "high",
            "{body}"
        );
        assert!(body.to_string().contains("\"shell\""), "Arko's tools");
        // 1000 input tokens at $2/M and 20 output at $12/M.
        assert!(
            (harness.spent() - 0.00224).abs() < 1e-9,
            "{}",
            harness.spent()
        );
        harness.crew.as_ref().unwrap().shutdown().await;
        managers.shutdown().await;
    }

    #[tokio::test]
    async fn the_next_message_resumes_claude_code_after_an_expired_login() {
        let temp = tempfile::tempdir().unwrap();
        let fake = temp.path().join("fake");
        std::fs::create_dir_all(&fake).unwrap();
        let script = serde_json::json!([
            [{"api_error": "authentication_failed", "text": "OAuth session expired", "status": 401}],
            [{"tool": "mcp__arko__complete_task", "input": {"summary": "Continued."}}],
        ]);
        std::fs::write(fake.join("script.json"), script.to_string()).unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), LLMClient::new(), false);
        let cc = ModelSettings {
            model: "cc:claude-opus-5-5".into(),
            effort: Effort::High,
            fast: false,
            cache_1h: false,
            handover_at: None,
        };
        let managers = on_models(&mut harness, &cc, &cc, &fake_claude_code(&fake));

        let end = harness
            .turn(Prompt::User("Count the files.".into()), &mut inputs)
            .await;
        assert!(matches!(end, TurnEnd::Failed));
        let (log, argv) = fake_log(&fake);
        assert_eq!(
            log.iter().filter(|entry| entry["event"] == "user").count(),
            1
        );
        let session = argv
            .iter()
            .find_map(|arg| arg.strip_prefix("--session-id="))
            .unwrap();
        let end = harness
            .turn(Prompt::User("I signed in again.".into()), &mut inputs)
            .await;
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Continued.");
        let (log, _) = fake_log(&fake);
        assert!(log.iter().any(|entry| {
            entry["event"] == "argv"
                && entry["argv"]
                    .as_array()
                    .unwrap()
                    .contains(&serde_json::json!(format!("--resume={session}")))
        }));
        assert!(log.iter().any(|entry| {
            entry["event"] == "user"
                && entry["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("I signed in again."))
        }));
        harness.crew.as_ref().unwrap().shutdown().await;
        managers.shutdown().await;
    }

    /// A turn on a Claude Code model (`cc:opus`), through arko's scripted
    /// stand-in for the `claude` CLI. The CLI is offered Arko's own tools and
    /// none of Claude Code's, Arko's shell runs the command and its guard
    /// refuses one outside the working directory, and the turn's spending
    /// shows as plan usage, not dollars.
    #[tokio::test]
    async fn a_turn_in_claude_code_runs_arko_s_tools_and_shows_plan_usage() {
        let temp = tempfile::tempdir().unwrap();
        let fake = temp.path().join("fake");
        std::fs::create_dir_all(&fake).unwrap();
        // Outside the working directory and the temporary directories,
        // which the guard lets commands change. It doesn't exist, so a
        // command the guard let through would change nothing.
        let outside = format!("~/arko-guard-test-{}", uuid::Uuid::new_v4().simple());
        let script = serde_json::json!([[
            {"rate_limit": {"status": "allowed", "unifiedWindows": {
                "five_hour": {"utilization": 0.12}, "seven_day": {"utilization": 0.03}}}},
            {"text": "Making the file.", "input_tokens": 1200},
            {"tool": "mcp__arko__shell", "input": {"command": "echo hi > made.txt"}},
            {"tool": "mcp__arko__shell", "input": {"command": format!("rm -rf {outside}")}},
            {"tool": "mcp__arko__complete_task", "input": {"summary": "Made it."}},
        ]]);
        std::fs::write(fake.join("script.json"), script.to_string()).unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), LLMClient::new(), false);
        let cc = ModelSettings {
            model: "cc:claude-opus-5-5".into(),
            effort: Effort::High,
            fast: false,
            cache_1h: false,
            handover_at: None,
        };
        let managers = on_models(&mut harness, &cc, &cc, &fake_claude_code(&fake));

        let end = tokio::time::timeout(
            Duration::from_secs(60),
            harness.turn(Prompt::User("Make a file.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Made it.");
        let workspace = &harness.settings.workspace;
        assert_eq!(
            std::fs::read_to_string(workspace.join("made.txt"))
                .unwrap()
                .trim(),
            "hi"
        );

        let (log, argv) = fake_log(&fake);
        assert_eq!(
            after(&argv, "--tools").as_deref(),
            Some(""),
            "no built-ins: {argv:?}"
        );
        assert_eq!(after(&argv, "--model").as_deref(), Some("claude-opus-5-5"));
        assert_eq!(after(&argv, "--effort").as_deref(), Some("high"));
        assert!(
            after(&argv, "--system-prompt").is_some_and(|prompt| prompt.contains("You are Arko")),
            "Arko's prompt replaces Claude Code's: {argv:?}"
        );
        let served: Vec<String> =
            log.iter().find(|entry| entry["event"] == "tools").unwrap()["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|tool| tool["name"].as_str().unwrap().to_string())
                .collect();
        for tool in [
            "shell",
            "terminal_start",
            "read_file",
            "ask_user",
            "start_agent",
        ] {
            assert!(served.iter().any(|name| name == tool), "{tool}: {served:?}");
        }
        let refused = log
            .iter()
            .filter(|entry| entry["event"] == "post")
            .find(|entry| entry["tool"] == "mcp__arko__shell" && entry["is_error"] == true)
            .expect("the command guard refused the rm");
        assert!(
            refused["output"]
                .as_str()
                .unwrap()
                .contains("outside the working directory"),
            "{refused}"
        );

        harness.flush_printer().await;
        let stats = harness.stats.lock().unwrap().clone();
        assert_eq!(
            stats.plan_usage.as_deref(),
            Some("Claude plan 5 h 12%, 7 d 3%")
        );
        assert_eq!(harness.spent(), 0.0, "the plan, not dollars");
        let reading = remote::Meter::read(harness.gauges.as_ref());
        assert_eq!(reading.cost, 0.0);
        // What the same calls would cost at Claude Opus 5.5's list prices.
        let api_price = reading.api_price.unwrap();
        assert!(api_price > 0.0, "{api_price}");
        let plans: Vec<_> = harness
            .stats
            .lock()
            .unwrap()
            .plan_status
            .values()
            .cloned()
            .collect();
        let lines = providers::cost_report(
            &harness.workflow().cost_ledger(),
            &harness.settings,
            &providers::main_run_costs(harness.workflow()),
            &plans,
        );
        assert_eq!(
            lines
                .iter()
                .map(|line| line.text.as_str())
                .collect::<Vec<_>>(),
            [
                "$0.00 billed in this session · 1.2k input and 20 output tokens",
                &format!(
                    "≈ {} at API prices, which the Claude plan covers",
                    remote::protocol::dollars(api_price)
                ),
                "12% of the Claude plan's 5 hours used and 3% of its week used",
            ]
        );
        assert_eq!(
            reading.plan_usage.as_deref(),
            Some("Claude plan 5 h 12%, 7 d 3%")
        );
        harness.crew.as_ref().unwrap().shutdown().await;
        managers.shutdown().await;
    }

    /// The workers can run on another provider than the main agent. Here
    /// the main agent is on the OpenAI mock and its worker in Claude Code,
    /// with Arko's tools only, and the worker's report reaches the main
    /// agent.
    #[tokio::test]
    async fn a_worker_in_claude_code_reports_to_a_main_agent_elsewhere() {
        use crate::mock_model::{ModelServer, complete, tool_call};
        let server = ModelServer::start(Arc::new(move |_, body: String| {
            Box::pin(async move {
                if body.contains("There are 3 files.") {
                    complete("m3", "Final: 3 files.")
                } else if body.contains("Started r1") {
                    complete("m2", "r1 is counting; its report follows.")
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
        let fake = temp.path().join("fake");
        std::fs::create_dir_all(&fake).unwrap();
        let script = serde_json::json!([[
            {"tool": "mcp__arko__shell", "input": {"command": "ls | wc -l"}},
            {"tool": "mcp__arko__complete_task", "input": {"summary": "There are 3 files."}},
        ]]);
        std::fs::write(fake.join("script.json"), script.to_string()).unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), false);
        let luna = harness.settings.main.clone();
        let cc = ModelSettings {
            model: "cc:claude-fable-5-1".into(),
            effort: Effort::Medium,
            fast: false,
            cache_1h: false,
            handover_at: None,
        };
        let managers = on_models(&mut harness, &luna, &cc, &fake_claude_code(&fake));
        assert!(harness.main_config.claude_code.is_none());
        assert!(harness.worker_config.runs_in_claude_code());

        let end = tokio::time::timeout(
            Duration::from_secs(60),
            harness.turn(Prompt::User("How many files?".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        if summary(&harness) != "Final: 3 files." {
            let end =
                tokio::time::timeout(Duration::from_secs(60), harness.finish_workers(&mut inputs))
                    .await
                    .unwrap();
            assert!(matches!(end, TurnEnd::Answered));
        }
        assert_eq!(summary(&harness), "Final: 3 files.");
        let (_, argv) = fake_log(&fake);
        assert_eq!(after(&argv, "--tools").as_deref(), Some(""), "{argv:?}");
        assert_eq!(after(&argv, "--model").as_deref(), Some("claude-fable-5-1"));
        assert_eq!(after(&argv, "--effort").as_deref(), Some("medium"));
        harness.crew.as_ref().unwrap().shutdown().await;
        managers.shutdown().await;
    }

    /// `/cost` on the ChatGPT login shows nothing billed, what the calls would
    /// cost at API prices, and the plan.
    #[tokio::test]
    async fn a_chatgpt_login_turn_bills_nothing_and_shows_its_api_price() {
        use crate::mock_model::{ModelServer, complete};
        let server = ModelServer::start(Arc::new(move |_, _| {
            Box::pin(async move { complete("1", "Done.") })
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let (mut harness, mut inputs, _sender) =
            harness(temp.path(), server.chatgpt_client(), false);
        let end = tokio::time::timeout(
            Duration::from_secs(30),
            harness.turn(Prompt::User("Do it.".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(harness.spent(), 0.0);
        let reading = remote::Meter::read(harness.gauges.as_ref());
        let api_price = reading.api_price.expect("the calls ran on the plan");
        assert!(api_price > 0.0);
        // As /cost reads it from the ledger.
        let ledger = providers::api_price(&harness.workflow().cost_ledger()).unwrap();
        assert!((api_price - ledger).abs() < 1e-9, "{api_price} {ledger}");
        assert_eq!(reading.costs.main.calls, 1);
        assert_eq!(reading.costs.main.billed, 0.0);
        assert!((reading.costs.main.list_price - api_price).abs() < 1e-9);
        assert_eq!(reading.costs.workers, remote::CostPart::default());
        let lines = providers::cost_report(
            &harness.workflow().cost_ledger(),
            &harness.settings,
            &providers::main_run_costs(harness.workflow()),
            &[],
        );
        assert_eq!(
            lines[0].text,
            "$0.00 billed in this session · 10 input and 5 output tokens"
        );
        assert_eq!(
            lines[1].text,
            format!(
                "≈ {} at API prices, which the ChatGPT plan covers",
                remote::protocol::dollars(api_price)
            )
        );
        harness.crew.as_ref().unwrap().shutdown().await;
    }

    /// `/cost` in a mixed session, with the main agent in Claude Code, on the
    /// plan, and its worker on an API key, each part with its own figure.
    #[tokio::test]
    async fn a_mixed_session_s_cost_shows_each_part() {
        use crate::mock_model::{ModelServer, complete};
        // The worker answers once the lead's first turn has ended, so its
        // report starts a turn of its own instead of coming as a note in
        // that one (which a busy machine could make happen).
        let first_turn_over = Arc::new(tokio::sync::Semaphore::new(0));
        let server = ModelServer::start(Arc::new({
            let first_turn_over = first_turn_over.clone();
            move |_, _| {
                let first_turn_over = first_turn_over.clone();
                Box::pin(async move {
                    let _over = first_turn_over.acquire().await;
                    complete("w", "There are 3 files.")
                })
            }
        }))
        .await;
        let temp = tempfile::tempdir().unwrap();
        let fake = temp.path().join("fake");
        std::fs::create_dir_all(&fake).unwrap();
        let script = serde_json::json!([
            [
                {"tool": "mcp__arko__start_agent", "input": {"agent": WORKER, "task": "Count the files."}, "input_tokens": 2000},
                {"tool": "mcp__arko__complete_task", "input": {"summary": "r1 is counting."}},
            ],
            [{"tool": "mcp__arko__complete_task", "input": {"summary": "Final: 3 files."}}],
        ]);
        std::fs::write(fake.join("script.json"), script.to_string()).unwrap();
        let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), false);
        let luna = harness.settings.main.clone();
        let cc = ModelSettings {
            model: "cc:claude-opus-5-5".into(),
            effort: Effort::High,
            fast: false,
            cache_1h: false,
            handover_at: None,
        };
        let managers = on_models(&mut harness, &cc, &luna, &fake_claude_code(&fake));
        let end = tokio::time::timeout(
            Duration::from_secs(60),
            harness.turn(Prompt::User("How many files?".into()), &mut inputs),
        )
        .await
        .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        first_turn_over.add_permits(1);
        let end =
            tokio::time::timeout(Duration::from_secs(60), harness.finish_workers(&mut inputs))
                .await
                .unwrap();
        assert!(matches!(end, TurnEnd::Answered));
        assert_eq!(summary(&harness), "Final: 3 files.");
        let lines = providers::cost_report(
            &harness.workflow().cost_ledger(),
            &harness.settings,
            &providers::main_run_costs(harness.workflow()),
            &[],
        );
        let texts: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(texts.len(), 3, "{texts:?}");
        assert!(texts[0].contains("billed in this session"), "{texts:?}");
        assert!(
            texts[1].starts_with("main agent ≈ $")
                && texts[1].contains("at API prices, on the Claude plan"),
            "{texts:?}"
        );
        assert!(
            texts[2].starts_with("workers $") && texts[2].contains("billed per token"),
            "{texts:?}"
        );
        assert!(lines[1].detail && lines[2].detail);
        assert_eq!((lines[1].level, lines[2].level), (1, 1));
        let reading = remote::Meter::read(harness.gauges.as_ref());
        assert!(reading.api_price.unwrap() > reading.cost && reading.cost > 0.0);
        harness.crew.as_ref().unwrap().shutdown().await;
        managers.shutdown().await;
    }

    /// A turn's footer says its cost and the session's the same way, with
    /// thousands marked, and a turn under half a cent is less than a cent.
    #[test]
    fn the_footer_says_the_turns_cost_as_dollars_are_said_everywhere() {
        for (turn, session, text) in [
            (4_007.05, 4_007.05, "$4,007.05 (session $4,007.05)"),
            (0.42, 1_234.5, "$0.42 (session $1,234.50)"),
            (0.004, 12.0, "< $0.01 (session $12.00)"),
            (0.0, 12.0, "$0.00 (session $12.00)"),
            (1.0, f64::INFINITY, "$1.00 (session —)"),
        ] {
            assert_eq!(cost_part(turn, session), text, "{turn} {session}");
        }
    }
}
