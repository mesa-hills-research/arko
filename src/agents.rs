//! The agents, the main agent the user talks with and the workers it can
//! hand tasks to. Their configurations depend only on the session's
//! settings, so a resumed session builds them again unchanged.

use arko_agents::agent_config::PathSafetyPolicy;
use arko_agents::builtins::{
    ASK_USER_TOOL_NAME, CLOSE_QUESTIONS_TOOL_NAME, EDIT_FILE_TOOL_NAME, LIST_FILES_TOOL_NAME,
    READ_FILE_TOOL_NAME, WRITE_FILE_TOOL_NAME,
};
use arko_agents::terminal::{MonitorTool, TerminalTool};
use arko_agents::{
    AgentConfig, AgentLLMConfig, AgentToolConfig, BuiltInEnvironmentDetail,
    EnvironmentDetailPlacement, EnvironmentDetailsConfig, HandoverConfig, PerToolConfigOverride,
};
use arko_ai::{AnthropicReasoningEffort, ChatGptWindows, Model, OpenAIEffort, Provider};
use serde::{Deserialize, Serialize};

use crate::billing::WorkerBilling;
use crate::builtin_skills::BuiltinSkills;
use crate::claude_code;
use crate::crew;
use crate::index;
use crate::providers::{self, OpenAiAuth};
use crate::session::Settings;
use crate::shell::SHELL_TOOL_NAME;
use crate::skills;

/// The agent the user talks with.
pub const MAIN: &str = "main";
/// The agent `main` hands tasks to.
pub const WORKER: &str = "worker";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[cfg_attr(feature = "tui", derive(clap::ValueEnum))]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    pub(crate) const ALL: [Self; 6] = [
        Self::Minimal,
        Self::Low,
        Self::Medium,
        Self::High,
        Self::Xhigh,
        Self::Max,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

impl std::str::FromStr for Effort {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        Self::ALL
            .into_iter()
            .find(|effort| effort.name().eq_ignore_ascii_case(text))
            .ok_or(())
    }
}

impl From<Effort> for AnthropicReasoningEffort {
    fn from(effort: Effort) -> Self {
        match effort {
            Effort::Minimal | Effort::Low => Self::Low,
            Effort::Medium => Self::Medium,
            Effort::High => Self::High,
            Effort::Xhigh => Self::XHigh,
            Effort::Max => Self::Max,
        }
    }
}

impl From<Effort> for OpenAIEffort {
    fn from(effort: Effort) -> Self {
        match effort {
            Effort::Minimal | Effort::Low => Self::Low,
            Effort::Medium => Self::Medium,
            Effort::High => Self::High,
            Effort::Xhigh => Self::XHigh,
            Effort::Max => Self::Max,
        }
    }
}

impl std::fmt::Display for Effort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Who picks the model of a worker (the `worker_models` setting). The hook
/// that starts each worker enforces it, so it changes at any time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "tui", derive(clap::ValueEnum))]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum ModelChoice {
    /// The main agent chooses a profile, model and effort for each worker,
    /// and can save profiles. New sessions start with this.
    #[default]
    Agent,
    /// The main agent starts workers with a profile only. A start with a
    /// model or an effort is refused.
    Profiles,
    /// Every worker runs the session's worker model.
    Session,
}

impl ModelChoice {
    pub const ALL: [ModelChoice; 3] = [
        ModelChoice::Agent,
        ModelChoice::Profiles,
        ModelChoice::Session,
    ];

    /// The name `/worker-models` takes and shows.
    pub fn name(self) -> &'static str {
        match self {
            ModelChoice::Agent => "agent",
            ModelChoice::Profiles => "profiles",
            ModelChoice::Session => "session",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|choice| choice.name().eq_ignore_ascii_case(text.trim()))
    }

    /// The choice as a settings page labels it. The terminal shows
    /// [`name`](Self::name), the word its command takes, instead.
    pub fn label(self) -> &'static str {
        match self {
            ModelChoice::Agent => "Main agent chooses",
            ModelChoice::Profiles => "Profiles only",
            ModelChoice::Session => "Session's worker model",
        }
    }

    /// The command that sets the choice, such as `/worker-models profiles`.
    /// An app sends it to the session as the user's input.
    pub fn command(self) -> String {
        format!("{} {}", crate::workers::MODELS_COMMAND, self.name())
    }

    /// What a settings list says under the choice, when its label leaves
    /// something out.
    pub fn note(self) -> Option<&'static str> {
        match self {
            ModelChoice::Agent => None,
            ModelChoice::Profiles => Some("Can't choose a model or effort."),
            ModelChoice::Session => Some("No worker starts workers."),
        }
    }

    /// What the choice means, as a sentence, as a command's reply says it.
    pub fn about(self) -> &'static str {
        match self {
            ModelChoice::Agent => {
                "The main agent chooses a profile, model and effort for each worker, and can save profiles."
            }
            ModelChoice::Profiles => {
                "The main agent starts workers with a profile only and can't choose a model or effort."
            }
            ModelChoice::Session => {
                "Every worker runs the session's worker model, and none starts workers."
            }
        }
    }
}

/// The deepest level of workers a session allows unless it says otherwise, meaning
/// the main agent's workers, and the workers those start.
pub const DEFAULT_WORKER_DEPTH: u32 = 2;
/// The most levels of workers a session can allow.
pub const MAX_WORKER_DEPTH: u32 = 4;

/// Models are named and resolved by [`crate::providers`].
pub use crate::providers::resolve_model;

/// One agent's model settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelSettings {
    /// A registered model ID.
    pub model: String,
    pub effort: Effort,
    /// Anthropic fast mode, or OpenAI's Fast mode over ChatGPT OAuth.
    pub fast: bool,
    /// The long prompt cache, on a model that has one
    /// ([`providers::takes_long_cache`]). That is an hour instead of 5 minutes
    /// on Claude models, and 12 hours instead of 30 minutes on OpenAI GPT-5.6
    /// and later with an API key. Named for Claude's, the first it meant.
    /// Off in sessions saved before it existed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cache_1h: bool,
    /// The input size, in tokens, at which the agent hands over. `None` in
    /// sessions saved before it was set per model, so the session's
    /// `handover_at` applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover_at: Option<usize>,
}

impl ModelSettings {
    pub fn describe(&self) -> String {
        // A model that doesn't reason takes no effort.
        let reasons = resolve_model(&self.model)
            .map_or(true, |model| !crate::providers::efforts(&model).is_empty());
        let mut details = Vec::new();
        if reasons {
            details.push(format!("{} effort", self.effort));
        }
        if self.fast {
            details.push("fast".to_string());
        }
        if self.cache_1h
            && let Ok(model) = resolve_model(&self.model)
        {
            details.push(format!("{} cache", providers::CacheChoice::of(&model).long));
        }
        if details.is_empty() {
            self.model.clone()
        } else {
            format!("{} ({})", self.model, details.join(", "))
        }
    }

    pub fn provider(&self) -> Result<Provider, String> {
        Ok(resolve_model(&self.model)?.provider)
    }

    /// A Claude model in Claude Code.
    pub fn in_claude_code(&self) -> bool {
        self.provider()
            .is_ok_and(|provider| provider == Provider::ClaudeCode)
    }

    pub fn in_antigravity(&self) -> bool {
        self.provider()
            .is_ok_and(|provider| provider == Provider::Antigravity)
    }

    /// A model with a long prompt cache to choose, so a worker's `cache`
    /// chooses ([`providers::takes_long_cache`]).
    fn takes_long_cache(&self, openai_auth: Option<OpenAiAuth>) -> bool {
        resolve_model(&self.model)
            .is_ok_and(|model| providers::takes_long_cache(&model, openai_auth))
    }

    pub(crate) fn llm_config(&self, thinking_text: bool) -> Result<AgentLLMConfig, String> {
        let model = resolve_model(&self.model)?;
        let generation_config =
            providers::generation(&model, self.effort, self.fast, self.cache_1h, thinking_text)?;
        Ok(AgentLLMConfig {
            model,
            generation_config,
        })
    }
}

/// What the agent configurations are built from.
pub struct AgentSettings<'a> {
    pub main: &'a ModelSettings,
    pub worker: &'a ModelSettings,
    /// What the configurations take from the session's providers, meaning how it
    /// reaches OpenAI models, and how Claude Code runs.
    pub providers: &'a providers::Setup,
    /// How many workers may run at once, where 0 turns them off and
    /// [`NO_LIMIT`] sets no limit.
    pub max_workers: u32,
    pub handover_at: usize,
    /// The models are asked for the text of their thinking, which the
    /// views show (not with `--hide-thinking`).
    pub thinking_text: bool,
    /// The MCP servers running, by name, which the main agent's
    /// instructions name. The main agent reaches them, and any added later,
    /// through `mcp`, which it has in every session.
    pub mcp_servers: &'a [String],
    /// Workers may reach a server, so the workers' instructions say how. A
    /// worker gets `mcp` at its start when its set holds a server (see
    /// `crew::WorkerSetup::tools_added`).
    pub mcp_for_workers: bool,
    /// The skill folders, read at the start of each run.
    pub skill_folders: &'a [std::path::PathBuf],
    /// Which of Arko's built-in skills the agents get, beside those in the
    /// folders.
    pub builtin_skills: &'a BuiltinSkills,
    /// Which built-in skills load automatically on which models
    /// (`builtin-skills.json`).
    pub skill_load: &'a crate::skill_load::LoadSettings,
    /// The search index tools, offered to both agents.
    pub index_tools: &'a [&'a str],
    /// Which tools both agents are offered, with `run_code` or not.
    pub tools: crate::code_mode::Tools,
    /// The indexes when the session started, named in the instructions
    /// when there are index tools.
    pub indexes: &'a [index::Known],
    /// The main agent ends its turns with a reply in plain text (see
    /// `Settings::text_replies`).
    pub text_replies: bool,
    /// The agents on `cc:` models have Claude Code compact their
    /// conversation at the handover size, else they hand over (see
    /// `Settings::cc_handover`).
    pub cc_compact: bool,
    /// A chat's agent (no tools), or an agent at work.
    pub mode: crate::session::Mode,
    /// A chat's instructions from the user, if any.
    pub chat_instructions: Option<&'a str>,
    /// The agents have the monitor tools. Not with -p, where Arko ends with
    /// the agent's turn and no one would hear the alerts.
    pub monitors: bool,
    /// Who picks the model of a worker. The main agent's instructions tell
    /// it only what it may choose.
    pub worker_models: ModelChoice,
    /// How many levels of workers the session allows. The main agent's
    /// instructions mention workers that start workers only when it is more
    /// than 1. (It can change while the session runs, and the start hook
    /// holds each start to it, so the instructions say what it was when the
    /// conversation started.)
    pub worker_depth: u32,
    /// The worker profiles when the session started, each with the model it
    /// names, which the main agent's instructions list.
    pub profiles: &'a [ProfileName],
    /// Whether workers may run on models billed per token, which the main
    /// agent's instructions say when it chooses their models.
    pub worker_billing: WorkerBilling,
}

/// A worker profile as the main agent's instructions name it, with its name and
/// the model it runs, when it names one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileName {
    pub name: String,
    pub model: Option<String>,
}

impl<'a> AgentSettings<'a> {
    /// What the session's agents are built from, meaning its `settings` on
    /// `providers`, without MCP servers, skills, or indexes. The session adds
    /// those once they are up.
    pub fn for_session(settings: &'a Settings, providers: &'a providers::Setup) -> Self {
        Self {
            main: &settings.main,
            worker: &settings.worker,
            providers,
            max_workers: settings.max_workers,
            handover_at: settings.handover_at,
            thinking_text: !settings.hide_thinking,
            mcp_servers: &[],
            mcp_for_workers: false,
            skill_folders: &[],
            builtin_skills: &settings.builtin_skills,
            skill_load: &crate::skill_load::NO_CHOICE,
            index_tools: &[],
            tools: settings.tools,
            indexes: &[],
            text_replies: settings.text_replies,
            cc_compact: !settings.cc_handover,
            mode: settings.mode,
            chat_instructions: settings.chat_instructions.as_deref(),
            monitors: true,
            worker_models: settings.worker_models,
            worker_depth: settings.worker_depth,
            profiles: &[],
            worker_billing: settings.worker_billing,
        }
    }

    /// Settings for tests, with `main` and `worker` on Arko's own providers, up
    /// to 4 workers, and nothing else on. Tests change what they test.
    #[cfg(test)]
    pub fn for_test(main: &'a ModelSettings, worker: &'a ModelSettings) -> Self {
        Self {
            main,
            worker,
            providers: Box::leak(Box::new(providers::Setup::new(None))),
            max_workers: 4,
            handover_at: 200_000,
            thinking_text: true,
            mcp_servers: &[],
            mcp_for_workers: false,
            skill_folders: &[],
            builtin_skills: &NO_BUILTIN_SKILLS,
            skill_load: &crate::skill_load::NO_CHOICE,
            index_tools: &[],
            tools: crate::code_mode::Tools::Classic,
            indexes: &[],
            text_replies: false,
            cc_compact: true,
            mode: crate::session::Mode::Agent,
            chat_instructions: None,
            monitors: true,
            worker_models: ModelChoice::Agent,
            worker_depth: DEFAULT_WORKER_DEPTH,
            profiles: &[],
            worker_billing: WorkerBilling::Api,
        }
    }
}

/// The choice of tests that look at what the built-in skills don't touch.
#[cfg(test)]
static NO_BUILTIN_SKILLS: BuiltinSkills = BuiltinSkills {
    none: true,
    off: Vec::new(),
};

/// How many indexes the instructions name, and `index_status` lists the rest.
const INDEXES_NAMED: usize = 20;

/// `max_workers` for no limit on how many workers run at once.
pub const NO_LIMIT: u32 = u32::MAX;

/// Tokens reserved below the Codex compaction threshold
/// ([`chatgpt_compaction_point`]) on a ChatGPT login. This covers the
/// handover request and report (a few thousand tokens) and any excess tool
/// results. Arko counts new results before each request, so only an
/// underestimate can take a step over the threshold.
pub const CHATGPT_HANDOVER_ROOM: usize = 22_000;

/// Returns the Codex compaction threshold for a ChatGPT context window of
/// `limit` tokens. Unless the catalog specifies a lower value,
/// `ModelInfo::auto_compact_token_limit` is 90% of the window (450k for
/// 500k and 244,800 for 272k).
fn chatgpt_compaction_point(limit: usize) -> usize {
    limit * 9 / 10
}

/// Default and maximum `/handover-at` for Claude models with a 1M-token
/// input limit on an API key or in Claude Code.
pub const CLAUDE_HANDOVER: usize = 950_000;

/// Returns the input token count at which an agent hands over unless
/// `--handover-at` overrides it. Defaults never exceed [`max_handover`]
/// (95% of the input limit). `openai_auth` selects the OpenAI login method.
///
/// - On a ChatGPT login, Codex compacts at 90% of the context window. Arko
///   hands over [`CHATGPT_HANDOVER_ROOM`] tokens earlier so the report
///   fits. The default windows
///   ([`chatgpt_oauth_max_input_tokens`](arko_ai::input_limit::chatgpt_oauth_max_input_tokens))
///   are smaller than the API limits. GPT-6.2 Sol, GPT-6.1 Sol, and GPT-6.1
///   Terra have 500k tokens and hand over at 428k. Other models have 272k
///   and hand over at 222,800. Raising `windows` to 872k
///   ([`crate::context_window`]) moves the handover to 762,800.
/// - Claude on an API key or in Claude Code hands over or compacts at
///   [`CLAUDE_HANDOVER`] or 95% of the input limit, whichever is lower.
/// - Other models use 80% of the input limit up to 500k for Claude on
///   OpenRouter and 200k otherwise. If the limit is unknown (for example,
///   the OpenRouter catalog is unavailable), Arko uses
///   [`providers::UNKNOWN_LIMIT_HANDOVER`].
pub fn default_handover(
    model: &Model,
    openai_auth: Option<OpenAiAuth>,
    windows: &ChatGptWindows,
) -> usize {
    let chatgpt = on_chatgpt(model, openai_auth);
    let Some(limit) = windows.effective_max_input_tokens(model, chatgpt) else {
        return providers::UNKNOWN_LIMIT_HANDOVER;
    };
    let most = limit / 5 * 4;
    let default = match model.provider {
        _ if chatgpt => chatgpt_compaction_point(limit).saturating_sub(CHATGPT_HANDOVER_ROOM),
        Provider::Anthropic | Provider::ClaudeCode => CLAUDE_HANDOVER,
        Provider::OpenRouter if providers::is_claude_slug(&model.id) => most.min(500_000),
        _ => most.min(200_000),
    };
    default.min(most_allowed(limit))
}

/// The handover size an agent's configuration keeps when none is given, its
/// model's [`default_handover`] at the usual window on the ChatGPT login. A
/// raised window moves the size the agent goes by as it runs
/// ([`crate::handover::automatic`]), while the configuration stays as saved.
pub fn configured_handover(model: &Model, openai_auth: Option<OpenAiAuth>) -> usize {
    default_handover(model, openai_auth, &ChatGptWindows::default())
}

/// The most an agent's handover size may be when its model accepts `limit`
/// tokens, 95% of it.
fn most_allowed(limit: usize) -> usize {
    limit / 20 * 19
}

/// Returns the largest `/handover-at` setting for `model` or `None` if the
/// input limit is unknown. The maximum is 95% of the input limit. If
/// `openai_auth` selects the ChatGPT login, `windows` can raise that limit.
///
/// The remaining space covers the handover request and excess tool results.
/// Arko truncates results that would exceed the limit. OpenAI reserves room
/// for output separately. Claude ends the reply at the context window
/// (`model_context_window_exceeded`) rather than rejecting a request whose
/// `max_tokens` extends beyond it.
pub fn max_handover(
    model: &Model,
    openai_auth: Option<OpenAiAuth>,
    windows: &ChatGptWindows,
) -> Option<usize> {
    windows
        .effective_max_input_tokens(model, on_chatgpt(model, openai_auth))
        .map(most_allowed)
}

/// Whether the session reaches `model` over the ChatGPT login.
fn on_chatgpt(model: &Model, openai_auth: Option<OpenAiAuth>) -> bool {
    model.provider == Provider::OpenAI
        && providers::way_of(model, openai_auth) == Some(OpenAiAuth::ChatGpt)
}

/// What an agent on `model` does at `tokens` of input. In Claude Code with
/// `cc_compact`, Claude Code compacts the conversation (its own `/compact`)
/// and the agent goes on in the same conversation. Otherwise, and on the
/// other providers, it hands over. It writes a report and goes on from it
/// in a fresh conversation.
pub(crate) fn handover(model: &ModelSettings, tokens: usize, cc_compact: bool) -> HandoverConfig {
    HandoverConfig {
        compact_in_claude_code: model.in_claude_code() && cc_compact,
        ..HandoverConfig::at_input_tokens(tokens)
    }
}

/// Whether an agent with `config` compacts in Claude Code instead of
/// handing over. A session saved before Arko compacted keeps handing over.
pub fn compacts(config: &AgentConfig) -> bool {
    config.runs_in_claude_code()
        && config
            .handover
            .as_ref()
            .is_some_and(|handover| handover.compact_in_claude_code)
}

/// arko's built-in file tools, which both agents have. (Sessions saved
/// while the agents edited with `apply_diff` have it instead of
/// `edit_file`, and it stays registered for them.)
pub const FILE_TOOL_NAMES: [&str; 4] = [
    READ_FILE_TOOL_NAME,
    LIST_FILES_TOOL_NAME,
    WRITE_FILE_TOOL_NAME,
    EDIT_FILE_TOOL_NAME,
];

/// The tools both agents have, meaning the shell, the terminal tools, and (with
/// `monitors`) the monitor tools.
pub fn terminal_tool_names(monitors: bool) -> Vec<String> {
    let monitors = if monitors {
        &MonitorTool::NAMES[..]
    } else {
        &[]
    };
    std::iter::once(SHELL_TOOL_NAME)
        .chain(TerminalTool::NAMES)
        .chain(monitors.iter().copied())
        .map(String::from)
        .collect()
}

/// The tools both agents have, meaning the shell, the terminal and monitor tools,
/// the file tools, and the search index tools. (The skills configuration
/// adds `load_skill` for each run, and the main agent has `mcp`.)
fn shared_tool_names(settings: &AgentSettings) -> Vec<String> {
    let mut tools = terminal_tool_names(settings.monitors);
    tools.extend(FILE_TOOL_NAMES.iter().map(|name| name.to_string()));
    tools.extend(settings.index_tools.iter().map(|name| name.to_string()));
    if settings.tools.offers_code() {
        tools.push(crate::code_mode::RUN_CODE.into());
    }
    tools
}

/// Both agents' tool configuration, where `tools` run without approval, and
/// `read_file` reads line ranges. The file tools may read and write
/// anywhere as far as the configuration goes. Whether they write outside
/// the working directory follows outside access, which can change while
/// the session runs, so a hook decides it (see `outside`), as the command
/// guard does for commands. Under `--tools code` the agent reaches those of
/// `tools` that code calls only from code.
fn tool_config(tools: Vec<String>, setting: crate::code_mode::Tools) -> AgentToolConfig {
    let anywhere = PerToolConfigOverride {
        out_of_workspace_path_policy: Some(PathSafetyPolicy::AutoApprove),
        ..PerToolConfigOverride::default()
    };
    let overrides = FILE_TOOL_NAMES
        .into_iter()
        .map(|name| (name.to_string(), anywhere.clone()))
        .collect();
    let mut config = AgentToolConfig {
        available_tool_names: tools,
        default_auto_approve_tool_use: true,
        tool_specific_configs: overrides,
        read_file_line_ranges: true,
        ..AgentToolConfig::default()
    };
    set_tool_names(&mut config, setting);
    config
}

/// The tool mode of an agent's saved configuration.
pub(crate) fn tools_of(config: &AgentConfig) -> crate::code_mode::Tools {
    use crate::code_mode::{CODE_ONLY, RUN_CODE, Tools};
    let tools = &config.tool_config;
    if !tools
        .available_tool_names
        .iter()
        .any(|name| name == RUN_CODE)
    {
        Tools::Classic
    } else if CODE_ONLY.iter().any(|name| tools.is_nested_only(name)) {
        Tools::Code
    } else {
        Tools::Both
    }
}

fn set_tool_names(config: &mut AgentToolConfig, setting: crate::code_mode::Tools) {
    use crate::code_mode::{CODE_ONLY, RUN_CODE};
    let mut offered = std::mem::take(&mut config.available_tool_names);
    if !setting.calls_only_from_code() {
        config.nested_only_tool_names.retain(|name| {
            if CODE_ONLY.contains(&name.as_str()) {
                offered.push(name.clone());
                false
            } else {
                true
            }
        });
    }
    offered.retain(|name| {
        if setting.calls_only_from_code() && CODE_ONLY.contains(&name.as_str()) {
            config.nested_only_tool_names.push(name.clone());
            false
        } else {
            name != RUN_CODE || setting.offers_code()
        }
    });
    if setting.offers_code() && !offered.iter().any(|name| name == RUN_CODE) {
        offered.push(RUN_CODE.into());
    }
    config.available_tool_names = offered;
}

/// Changes only the tools named by `/tools` and the instructions for them.
/// A conversation keeps its model, effort, skills, and any other tools it had.
pub(crate) fn set_tools(config: &mut AgentConfig, setting: crate::code_mode::Tools) {
    let before = tools_of(config);
    if before == setting {
        return;
    }
    let tools = &config.tool_config;
    if let Some(at) = code_instruction_position(&config.instructions) {
        if before.calls_only_from_code() {
            let guidance = &config.instructions[at..];
            if let Some((paragraph, _)) = guidance.split_once("\n\n")
                && paragraph.ends_with(CODE_INSTRUCTION)
            {
                let end = at + paragraph.len() + 2;
                config.instructions.replace_range(at..end, "");
            }
        } else if setting.calls_only_from_code() {
            let guidance = code_only_instructions(|name| {
                tools.is_nested_only(name)
                    || tools.available_tool_names.iter().any(|tool| tool == name)
            });
            config.instructions.insert_str(at, &guidance);
        }
    }
    set_tool_names(&mut config.tool_config, setting);
}

fn environment() -> EnvironmentDetailsConfig {
    let detail = BuiltInEnvironmentDetail {
        include: true,
        placement: EnvironmentDetailPlacement::SystemPrompt,
        depth: None,
    };
    EnvironmentDetailsConfig {
        current_working_directory: detail.clone(),
        current_datetime: detail.clone(),
        operating_system: detail,
        ..EnvironmentDetailsConfig::default()
    }
}

/// How the main agent ends its turns, as Arko tells the user. With
/// `text_replies`, a plain reply, else a `complete_task` call.
pub fn replies_text(text_replies: bool) -> &'static str {
    if text_replies {
        "the agent ends its turn with a plain reply"
    } else {
        "the agent ends its turn by calling complete_task"
    }
}

/// What ends a context update that gives the main agent a note the user
/// typed, where the agent answers it. Text it writes only in its thinking may
/// never reach the user, and the rule that says so in its instructions is far
/// from the note. The agent answers with `message_user`, also when the note
/// cut a wait short, or in its reply when its turn ends anyway. An agent
/// without it (a session saved when a main agent that replies in text had
/// none) answers in text beside its next call. A chat has no calls to
/// answer beside, and so no hint.
pub fn operator_note_hint(config: &AgentConfig) -> Option<&'static str> {
    let tools = &config.tool_config;
    if tools.chat {
        None
    } else if tools
        .available_tool_names
        .iter()
        .any(|name| name == crate::message::MESSAGE_USER)
    {
        Some(
            "Text you write only in your thinking may never reach the user, and a long wait is where that is most likely. Answer a question in the notes above with `message_user`, even if they cut a wait short, or in your reply if your turn is ending anyway.",
        )
    } else {
        Some(
            "Text you write only in your thinking may never reach the user, and a long wait is where that is most likely. Answer a question in the notes above in the text you write beside your next tool call.",
        )
    }
}

/// What agents on `cc:` models do at the handover size. With `cc_compact`,
/// Claude Code compacts their conversation, else they hand over.
pub fn cc_text(cc_compact: bool) -> &'static str {
    if cc_compact {
        "Claude Code compacts the conversation, and the agent goes on in it"
    } else {
        "the agent writes a report and goes on from it in a fresh conversation"
    }
}

/// The main agent's configuration. With `text_replies` it ends its turns
/// with a reply in plain text (`text_reply_ends_task`), without
/// `complete_task`. Without, it ends them with `complete_task`, whose
/// summary is its reply. Either way it answers what the user types
/// meanwhile with `message_user`, which shows a message without ending the
/// turn.
pub fn main_config(settings: &AgentSettings) -> Result<AgentConfig, String> {
    if settings.mode == crate::session::Mode::Chat {
        return crate::chat::config(settings);
    }
    let mut tools = shared_tool_names(settings);
    // The MCP servers, also in a session with none, so the agent can add one.
    tools.push(crate::mcp::MCP_TOOL_NAME.into());
    tools.push(ASK_USER_TOOL_NAME.into());
    tools.push(CLOSE_QUESTIONS_TOOL_NAME.into());
    tools.push(crate::message::MESSAGE_USER.into());
    tools.extend(crate::kept_notes::TOOL_NAMES.map(String::from));
    if settings.max_workers > 0 {
        tools.extend(crew::LEAD_TOOL_NAMES.iter().map(|name| name.to_string()));
    }
    // The main agent saves and removes skills, offered from the start of
    // every conversation with `load_skill`, so its tool list never changes.
    let skills = skills::agent_config(
        settings.skill_folders,
        settings.builtin_skills,
        settings.skill_load,
        &settings.main.model,
        false,
    );
    if skills.is_some() {
        tools.extend(crate::skill_install::TOOL_NAMES.map(String::from));
    }
    let mut instructions = main_instructions(settings);
    instructions.push_str(&tool_instructions(settings, false));
    if settings.max_workers > 0 {
        instructions.push_str(&worker_instructions(settings));
    }
    let mut tool_config = tool_config(tools, settings.tools);
    tool_config.text_reply_ends_task = settings.text_replies;
    // It may ask with wait false when no answer could change its work.
    tool_config.async_questions = true;
    let mut builder = AgentConfig::builder(
        MAIN.into(),
        "Arko".into(),
        settings.main.llm_config(settings.thinking_text)?,
    )
    .role_description(
        "You are Arko, a general-purpose agent working in a terminal on the user's computer. You help with software engineering and anything else the user asks: you investigate, run commands, create and change files, and report back.".into(),
    )
    .instructions(instructions)
    .tool_config(tool_config)
    .environment_details_config(environment())
    .handover(handover(
        settings.main,
        settings.main.handover_at.unwrap_or(settings.handover_at),
        settings.cc_compact,
    ));
    if !settings.text_replies {
        builder = builder.complete_task_summary_prompt_override(
            "Your reply to the user's latest message, in full: what you did, what you found, and anything you need from them. They read it as your message (Markdown, shown as plain text)."
                .into(),
        );
    }
    if let Some(skills) = skills {
        builder = builder.skills_config(skills);
    }
    if settings.main.in_claude_code() {
        builder = builder.claude_code(settings.providers.claude_code.clone());
    } else if settings.main.in_antigravity() {
        builder = builder.antigravity(crate::antigravity::for_agent(
            &settings.providers.antigravity,
            settings.main,
        )?);
    }
    builder.build().map_err(|error| error.to_string())
}

/// What a worker run on `worker` starts with that its model decides, meaning the
/// model with its generation settings, Claude Code's settings, the
/// handover size (`handover_at` unless the model's settings give one), and
/// which of the built-in skills `builtin` gives load automatically on it
/// (`load`). `worker_config` builds the session's worker model the same way.
pub(crate) fn worker_setup(
    worker: &ModelSettings,
    providers: &providers::Setup,
    thinking_text: bool,
    handover_at: usize,
    cc_compact: bool,
    (builtin, load): (&BuiltinSkills, &crate::skill_load::LoadSettings),
) -> Result<crew::WorkerSetup, String> {
    let model = resolve_model(&worker.model)?;
    if worker.fast {
        providers::check_openai_fast(&model, providers.openai_auth.of(&model))?;
    }
    let model_names = skills::model_names(&model);
    Ok(crew::WorkerSetup {
        llm_config: worker.llm_config(thinking_text)?,
        claude_code: worker
            .in_claude_code()
            .then(|| claude_code::worker_settings(&providers.claude_code)),
        antigravity: worker
            .in_antigravity()
            .then(|| crate::antigravity::for_agent(&providers.antigravity, worker))
            .transpose()?,
        handover: Some(handover(
            worker,
            worker.handover_at.unwrap_or(handover_at),
            cc_compact,
        )),
        tools: None,
        context_added: None,
        tools_added: Vec::new(),
        profile: None,
        effort: None,
        skills: None,
        mcp: None,
        left_out: None,
        embedded_auto_load: Some(load.auto_loaded(builtin, &model_names)),
        model_names: Some(model_names),
    })
}

pub fn worker_config(settings: &AgentSettings) -> Result<AgentConfig, String> {
    let mut instructions = String::from(
        "# Your task\n\
         Make reasonable choices yourself, and say which in your report. If something blocks you, report what and why.\n\n\
         # The lead\n\
         The lead's messages reach you as workflow context updates from your lead. Take them into account. A message that arrives as you finish comes back to you, and you report again. After your report, the lead may send you follow-up work, which continues this conversation. The user may also write to you directly. Their messages reach you the same way, marked as from the user, and you treat them as the lead's.\n\n\
         Use `message_user` only to reply to the user after they write to you directly. Send everything else to your lead with `message_agent` (to `lead`), which is how it hears from you before your report. Send it key progress, a question that needs its answer, a blocker or a result, and leave out routine steps such as \"reading the files now\". Text written only in your thinking may never reach anyone, and a long wait is where that is most likely.\n",
    );
    instructions.push_str(&tool_instructions(settings, true));
    let mut builder = AgentConfig::builder(
        WORKER.into(),
        "worker".into(),
        settings.worker.llm_config(settings.thinking_text)?,
    )
    .role_description(
        "A subagent that carries out one task the lead agent hands it (an investigation, a change, a review), with a shell, a terminal and file tools, and reports back.".into(),
    )
    .instructions(instructions)
    .tool_config(tool_config(
        {
            let mut tools = shared_tool_names(settings);
            tools.extend(crew::WORKER_TOOL_NAMES.iter().map(|name| name.to_string()));
            tools
        },
        settings.tools,
    ))
    .environment_details_config(environment())
    .complete_task_summary_prompt_override(
        "Your report to the lead, the only thing it sees of your work: what you did and found, with the evidence (file paths and line numbers, the commands you ran and what they showed), every file you changed and the commits you made, and anything unfinished. Mark what you couldn't confirm, and say where you looked."
            .into(),
    )
    .handover(handover(
        settings.worker,
        settings.worker.handover_at.unwrap_or(settings.handover_at),
        settings.cc_compact,
    ));
    if let Some(skills) = skills::agent_config(
        settings.skill_folders,
        settings.builtin_skills,
        settings.skill_load,
        &settings.worker.model,
        true,
    ) {
        builder = builder.skills_config(skills);
    }
    if settings.worker.in_claude_code() {
        builder = builder.claude_code(claude_code::worker_settings(
            &settings.providers.claude_code,
        ));
    } else if settings.worker.in_antigravity() {
        builder = builder.antigravity(crate::antigravity::for_agent(
            &settings.providers.antigravity,
            settings.worker,
        )?);
    }
    builder.build().map_err(|error| error.to_string())
}

fn main_instructions(settings: &AgentSettings) -> String {
    // How a turn goes and ends.
    let turns = if settings.text_replies {
        "The user talks with you in a terminal. Each of their messages starts a turn: work on it with your tools for as long as it takes. When you're done, reply without calling a tool. That reply ends your turn, and the user reads it as your message, so write your answer there in full. Text you write beside tool calls is shown to the user as you work: keep it to short progress notes."
    } else {
        "The user talks with you in a terminal. Each of their messages starts a turn: work on it with your tools for as long as it takes, then end the turn by calling `complete_task`, whose summary is your reply. Text you write outside tool calls is shown to the user as you work; keep it to short progress notes, and don't repeat your reply in it."
    };
    // A note can end a wait for the workers early, and the agent has
    // answered such a note in its thinking and waited again.
    let waiting = if settings.max_workers > 0 {
        " A note can also end a `wait_for_agents` call early. Answer it with `message_user` before you wait again, as waiting again without answering is a mistake."
    } else {
        ""
    };
    // What ends a turn, as a note's answer must not.
    let ending = if settings.text_replies {
        "Only a response without a tool call ends your turn, so don't answer a note that way unless you're done."
    } else {
        "Every response of yours must call a tool: a reply in plain text, without one, is an error."
    };
    let kept_notes = format!(
        "Kept notes (`keep_note`) come back after a handover or a compaction. Keep a running status in one note and update it with `replaces` rather than adding a note each time, and forget notes that no longer matter with `forget_note`. The notes hold {} KB in all.",
        crate::kept_notes::MAX_BYTES / 1024
    );
    format!(
        "# How this conversation works\n\
         {turns}\n\n\
         When a step doesn't need the user, keep going. End the turn to ask only when you can't continue without them, or before something destructive or hard to undo that they didn't ask for: deleting data they may want, force-pushing, publishing, or changing things outside the working directory.\n\n\
         The user can type while you work. What they type reaches you as a note from the operator: take it into account in the work you're doing. When a note asks you something or needs an answer before you finish (a question, \"progress?\"), answer it with `message_user` and carry on with your work, or in your reply if your turn is ending anyway.{waiting} Use `message_user` too for anything they must know before you finish. Never repeat in your reply, or beside a call, what a message already said. The user may not see your thinking. In Claude Code (cc: models) and on the ChatGPT login they see none of it, and through the providers' APIs at most a summary. Text beside your calls reaches them too, but text meant for them can slip into your thinking, so an answer to them goes in `message_user` or your reply. {ending}\n\n\
         When you need the user to decide something (a choice between approaches with real trade-offs, missing information only they have), ask with `ask_user`. A user message may answer open questions (`(This message answers q3.)`) or list those still open (`(Still open: q5.)`). Don't re-ask a question that is still open. If Arko runs without a terminal, `ask_user` says so and you decide.\n\n\
         {kept_notes}\n"
    )
}

const TOOLS_INTRO: &str = "\n# Tools\nPaths and file names the user gives are relative to the working directory unless they say otherwise: look for them there, not across the disk.\n\n";

const CODE_INSTRUCTION: &str = "are reachable only from code. Call them with `run_code`, as its description shows, also for a single read, edit or command.";

/// Older conversations have a Tools section without the current opening paragraph.
fn code_instruction_position(instructions: &str) -> Option<usize> {
    if let Some(at) = instructions.find(TOOLS_INTRO) {
        return Some(at + TOOLS_INTRO.len());
    }
    let tools = instructions
        .strip_prefix("# Tools\n")
        .or_else(|| instructions.split_once("\n# Tools\n").map(|(_, rest)| rest))?;
    Some(instructions.len() - tools.strip_prefix('\n').unwrap_or(tools).len())
}

fn code_only_instructions(has: impl Fn(&str) -> bool) -> String {
    let names: Vec<String> = crate::code_mode::CODE_ONLY
        .iter()
        .filter(|name| has(name))
        .map(|name| format!("`{name}`"))
        .collect();
    format!("{} {CODE_INSTRUCTION}\n\n", crate::and_list(&names))
}

/// The Tools section and the sections of the tools the session has, for
/// the main agent or (`worker`) a worker.
fn tool_instructions(settings: &AgentSettings, worker: bool) -> String {
    let uses = "searching (prefer `rg`), building, testing, git, and running programs";
    // A worker's monitors stop with its run, and its alerts reach it only
    // while it works.
    let monitors = match (settings.monitors, worker) {
        (false, _) => "",
        (true, false) => {
            " Use `monitor_start` instead of polling, as soon as a wait or watch begins, without being asked. Its alerts start a turn while you wait for the user."
        }
        (true, true) => {
            " Use `monitor_start` instead of polling, as soon as a wait or watch begins, without being asked. Your monitors stop when your run ends."
        }
    };
    let waits = waiting_rule(settings, worker);
    let from_code = if settings.tools.calls_only_from_code() {
        code_only_instructions(|name| {
            FILE_TOOL_NAMES.contains(&name)
                || name == SHELL_TOOL_NAME
                || settings.index_tools.contains(&name)
        })
    } else {
        String::new()
    };
    let mut text = format!(
        "{TOOLS_INTRO}{from_code}\
         Use `shell` for what you would do in a terminal: {uses}. Use the terminal tools only when `shell` doesn't fit: for servers, watchers, long builds you want to keep an eye on, and programs that ask questions. Cancel the jobs you start once you no longer need them. {waits}{monitors}\n\n\
         Change files with `edit_file` and `write_file` rather than with heredocs and scripts in the shell, which fail on long text. Put several changes to one file in one `edit_file` call with `edits`. Use the shell for mechanical changes across many files, such as a rename with `sed`.\n\n\
         A command guard refuses commands that would delete, move or overwrite the filesystem root, the home directory, system directories or devices, and paths outside the working directory and temporary directories unless the user has turned on outside access. When the working directory is the home directory or another folder of many projects, it also refuses deleting or moving the folders near its top, which may be whole projects, and changing its hidden files and folders, such as `.ssh`. The file tools' writes follow the same rules. The user can turn outside access on and off at any time, and a note tells you when they do. A refusal is the guard working, not an obstacle: don't rephrase, split or encode the command to get past it. Do the work another way, or say what was refused and why you needed it.\n",
    );
    if !settings.index_tools.is_empty() {
        text.push_str("\n# Search indexes\n");
        if settings.indexes.iter().any(|known| known.place.is_some()) {
            text.push_str(
                "Use `index_search` when searching indexed code or docs by meaning or for full definitions.\n\n",
            );
        }
        text.push_str(&known_indexes(settings.indexes));
        text.push('\n');
    }
    if worker && settings.mcp_for_workers {
        text.push_str(
            "\n# MCP servers\n\
             If you have the `mcp` tool, it reaches the MCP servers you were given, programs that give you more tools. List them with action servers and a server's tools with action tools, then call the one you need. They act outside the command guard, so take the same care with what they change.\n",
        );
    } else if !worker && !settings.mcp_servers.is_empty() {
        text.push_str(&format!(
            "\n# MCP servers\n\
             The `mcp` tool reaches MCP servers, programs that give you more tools ({} when the session started). List a server's tools with action tools, then call the one you need. They act outside the command guard, so take the same care with what they change. To add a server, use action add, which the user approves.\n",
            crate::and_list(settings.mcp_servers)
        ));
    }
    let builtin = settings.builtin_skills.given().next().is_some();
    if !settings.skill_folders.is_empty() || builtin {
        let folders = settings
            .skill_folders
            .iter()
            .map(|folder| format!("`{}`", folder.display()))
            .collect::<Vec<_>>()
            .join(", ");
        // Where the skills are, and where a skill's other files are.
        let (from, files) = match (folders.is_empty(), builtin) {
            (false, false) => (format!(", from these folders: {folders}"), true),
            (false, true) => (
                format!(", built into Arko and from these folders: {folders}"),
                true,
            ),
            (true, _) => (", built into Arko".to_string(), false),
        };
        let files = if files {
            " A skill's other files, such as scripts and templates, are in its folder (usually named after the skill) in one of these, and the paths a skill gives are relative to that folder."
        } else {
            ""
        };
        // The main agent saves skills (`add_skill`).
        let saving = if worker { "" } else { SAVING_SKILLS };
        text.push_str(&format!(
            "\n# Skills\n\
             Skills are instructions for particular kinds of work{from}. When a skill's description fits your task, load it with `load_skill` before you start, and follow it.{files}{saving}\n"
        ));
    }
    text
}

/// The indexes covering or inside the working directory, plus the count of any
/// remaining indexes (`index_status` lists all of them). When none covers the
/// working directory, tells the agent to use `rg` or create one first.
fn known_indexes(indexes: &[index::Known]) -> String {
    if indexes.is_empty() {
        return "No index covers the working directory (there were no indexes when this session started). Search it with `rg`, or create one with `index_create`.".to_string();
    }
    let local: Vec<&index::Known> = indexes
        .iter()
        .filter(|known| known.place.is_some())
        .collect();
    let other = indexes.len() - local.len();
    let mut text = if local.is_empty() {
        "No index covers the working directory, so `index_search` can't search it. Search it with `rg`, or create its index with `index_create` first.".to_string()
    } else {
        let mut out = String::from("Indexes for this working directory:");
        for known in local.iter().take(INDEXES_NAMED) {
            out.push_str(&format!(
                "\n- `{}`: {}, `{}`",
                known.name,
                known.kind,
                known.root.display()
            ));
            if let Some(place) = known.place {
                out.push_str(&format!(" ({place})"));
            }
        }
        if local.len() > INDEXES_NAMED {
            out.push_str(&format!(
                "\n- and {} more (`index_status` lists them)",
                local.len() - INDEXES_NAMED
            ));
        }
        out
    };
    if other > 0 {
        let noun = if other == 1 { "index" } else { "indexes" };
        text.push_str(&format!(
            "\nPlus {other} other {noun} (`index_status` lists them)."
        ));
    }
    text
}

/// What the main agent is told of choosing a worker's model (see
/// `worker_options`).
const CHOOSING: &str = "A worker runs on the session's worker model unless you choose a profile, or a model and effort. Use a strong plan model for open-ended work and debugging, a smaller model for bounded or mechanical work, and a model from another maker for a second opinion. `worker_options` lists the profiles and the models usable now with their prices. Set `cache` to `long` for a worker you will send more work to after it reports, and to `short` for a one-off.";

/// What the main agent is told of saving skills, in its Skills section.
pub(crate) const SAVING_SKILLS: &str = "\n\nSave a skill with `add_skill` when instructions would help later conversations or workers, such as this project's release steps or a workaround for a tool, and change one an agent saved with `edit_skill`. Give models an exact id for a workaround tied to one release, and a short name or pattern for advice that should carry over to the family's next release.";

/// What it is told of saving a profile.
const SAVING: &str = "When several workers share a setup, save it once with `save_worker_profile` and start them by its name.";

/// What the main agent is told of workers that start workers (the `nested`
/// parameter of `start_agent`), when the session's depth and its way of
/// choosing the workers' models let them.
pub(crate) const NESTING: &str = "A worker you start with `nested: true` can start workers of its own, for a part of the work that splits again.";

/// What a worker started with `nested` is told in its first message, after
/// its profile's instructions. It is part of that message, not of the
/// worker's instructions, so a worker that resumes keeps what it was told
/// when it started.
pub(crate) const NESTED_INSTRUCTIONS: &str = "# Workers of your own\nYou can start workers with `start_agent`. They report to you, and what your lead reads is your own report. Use them for parts of your task that can run apart, and do small things yourself. Start them on the profiles and models your task names. You can't report while they run, so wait for them with `wait_for_agents` or stop the ones you don't need with `stop_agent`. Stopping you stops them. If a worker of yours works in a worktree (`isolated: true`), commit what it needs first and merge its branch into yours before you report.";

/// What the main agent is told of paying for workers under `billing`, when
/// it chooses their models, meaning the plans first, and what a model billed per
/// token takes.
pub(crate) fn billing_words(billing: WorkerBilling) -> &'static str {
    match billing {
        WorkerBilling::Plans => {
            "The user lets workers run only on their plans (`cc:` and `agy:` models or the ChatGPT login), so a start on a model billed per token is refused."
        }
        WorkerBilling::Ask => {
            "Prefer the models on the user's plans (`cc:` and `agy:` models or the ChatGPT login) when they do the job. A worker on a model billed per token starts only once the user allows it, so choose one only when the job needs it."
        }
        WorkerBilling::Api => {
            "Prefer the models on the user's plans (`cc:` and `agy:` models or the ChatGPT login) when they do the job, since models billed per token cost the user money."
        }
    }
}

/// What it is told when the user lets it start workers with a profile only.
const PROFILES_ONLY: &str = "A worker runs on the session's worker model unless you start it with a profile the user saved. `worker_options` lists the profiles with their models and what the models cost.";

/// The profiles when the session started, as a sentence. Nothing when
/// there were none.
fn profile_names(profiles: &[ProfileName]) -> String {
    if profiles.is_empty() {
        return String::new();
    }
    let named: Vec<String> = profiles
        .iter()
        .take(INDEXES_NAMED)
        .map(|profile| match &profile.model {
            Some(model) => format!("`{}` ({model})", profile.name),
            None => format!("`{}`", profile.name),
        })
        .collect();
    let more = match profiles.len().saturating_sub(INDEXES_NAMED) {
        0 => String::new(),
        more => format!(", and {more} more"),
    };
    format!(
        "\nThe profiles when this session started were {}{more}. `worker_options` lists the current ones.\n",
        crate::and_list(&named)
    )
}

/// When to start a fresh worker instead of continuing one whose cache
/// expired, for the end of [`cache_paragraph`]. `message_agent` says what
/// continuing costs and how to confirm it (see `worker_cache`).
fn uncached_continue_words() -> String {
    format!(
        "Once a finished worker's cache has expired, continuing it reads its whole conversation again at the full price, so past {}k tokens start a fresh worker unless you need its context. `message_agent` says what continuing costs and asks first.",
        crate::worker_cache::CONFIRM_TOKENS / 1000
    )
}

/// How a worker's prompt cache works on the session's worker model, for
/// the main agent that chooses `start_agent`'s `cache`.
fn cache_paragraph(settings: &AgentSettings) -> String {
    let auth = &settings.providers.openai_auth;
    if settings.worker.in_claude_code() {
        format!(
            "\nA worker runs in Claude Code and keeps a prompt cache of its conversation. Set `start_agent`'s `cache` to `long` (an hour) for a worker you will send more work to after it reports, and to `short` (5 minutes) for a one-off. Without `cache`, Claude Code uses an hour on a Claude plan. {}\n",
            uncached_continue_words()
        )
    } else if let Ok(model) = resolve_model(&settings.worker.model)
        && settings.worker.takes_long_cache(auth.of(&model))
    {
        let choice = providers::CacheChoice::of(&model);
        format!(
            "\nA worker keeps a prompt cache of its conversation for {} after its last step, or {} with a long cache. Set `start_agent`'s `cache` to `long` for a worker you will send more work to after it reports, and to `short` for a one-off. A long cache costs more to write, {} the input price instead of 1.25 times, and reads cost the same. The default is `{}`. {}\n",
            choice.short_words,
            choice.long_words,
            choice.long_write,
            if settings.worker.cache_1h {
                "long"
            } else {
                "short"
            },
            uncached_continue_words()
        )
    } else if resolve_model(&settings.worker.model)
        .is_ok_and(|model| on_chatgpt(&model, auth.of(&model)))
    {
        format!(
            "\nA worker keeps a prompt cache of its conversation for 30 minutes after its last step (ChatGPT's cache, which no setting changes). {}\n",
            uncached_continue_words()
        )
    } else {
        String::new()
    }
}

/// How to wait. An agent that ends its turn or sleeps while its jobs or
/// workers run lets its prompt cache lapse, and the wait tools return
/// before it does. A worker that ends its turn ends its run, so only the
/// main agent is told not to.
fn waiting_rule(settings: &AgentSettings, worker: bool) -> String {
    let jobs = if settings.monitors {
        "for a job or a monitor"
    } else {
        "for a job"
    };
    let not = if worker {
        "rather than with `sleep`"
    } else {
        "rather than with `sleep` or by ending your turn"
    };
    if worker || settings.max_workers > 0 {
        format!(
            "When you have nothing to do but wait, wait with `terminal_control wait` {jobs} and with `wait_for_agents` for workers and messages, {not}."
        )
    } else {
        format!(
            "When you have nothing to do but wait {jobs}, wait with `terminal_control wait`, {not}."
        )
    }
}

fn worker_instructions(settings: &AgentSettings) -> String {
    let limit = if settings.max_workers == NO_LIMIT {
        "There is no limit on how many run at once.".to_string()
    } else {
        format!(
            "At most {} run at once. Additional starts wait in a queue.",
            settings.max_workers
        )
    };
    let mut text = format!(
        "\n# Workers\n\
         `start_agent` with `agent: worker` starts a worker, a subagent with your tools that carries out one task while you go on with your own work. {limit}\n\n\
         Use workers for independent parts of a large task, or to keep a long investigation out of your own context, and do small things yourself. Give each worker enough context to finish its part, link workers whose results affect each other, and check what a worker reports before you rely on it.\n\n\
         A worker that changes files works in a worktree of its own (`isolated: true`), a checkout of the current commit on its own branch, so workers don't edit each other's files or yours. Commit what it needs first. When it reports, review its branch, merge it, and remove the worktree with `stop_agent`. Investigations, reviews and small changes to files no one else touches can run in the working directory.\n\n\
         Workers report on their own. Their reports and messages reach you as notes from their runs (`r1` and so on) while you work. Send follow-up work to the worker that already knows the code with `message_agent`.\n"
    );
    // With every worker on the session's model, or with one level, none
    // starts workers.
    if settings.worker_models != ModelChoice::Session && settings.worker_depth > 1 {
        text.push_str(&format!("\n{NESTING}\n"));
    }
    match settings.worker_models {
        ModelChoice::Agent => {
            text.push_str(&format!(
                "\n{CHOOSING} {}\n\n{SAVING}\n{}",
                billing_words(settings.worker_billing),
                profile_names(settings.profiles)
            ));
        }
        ModelChoice::Profiles => {
            text.push_str(&format!(
                "\n{PROFILES_ONLY} {}\n{}",
                billing_words(settings.worker_billing),
                profile_names(settings.profiles)
            ));
        }
        // Every worker runs the session's worker model, so its prompt cache
        // is the one thing left to choose.
        ModelChoice::Session => text.push_str(&cache_paragraph(settings)),
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use arko_agents::builtins::APPLY_DIFF_TOOL_NAME;
    use arko_ai::{AnthropicCacheTtl, OpenAIServiceTier};

    /// No built-in skill choice, for `worker_setup` in tests that don't look
    /// at skills.
    const NO_SKILL_CHOICE: (&BuiltinSkills, &crate::skill_load::LoadSettings) =
        (&NO_BUILTIN_SKILLS, &crate::skill_load::NO_CHOICE);

    fn model(name: &str, fast: bool) -> ModelSettings {
        ModelSettings {
            model: providers::model_name(&resolve_model(name).unwrap()),
            effort: Effort::Xhigh,
            fast,
            cache_1h: false,
            handover_at: None,
        }
    }

    #[test]
    fn the_long_cache_is_asked_for_only_when_enabled() {
        let opus = model("opus", false);
        let config = main_config(&AgentSettings::for_test(&opus, &opus)).unwrap();
        assert_eq!(config.llm_config.generation_config.claude_cache_ttl(), None);
        let opus = ModelSettings {
            cache_1h: true,
            handover_at: None,
            ..opus
        };
        let config = main_config(&AgentSettings::for_test(&opus, &opus)).unwrap();
        assert_eq!(
            config.llm_config.generation_config.claude_cache_ttl(),
            Some(AnthropicCacheTtl::OneHour)
        );
        let config = worker_config(&AgentSettings::for_test(&opus, &opus)).unwrap();
        assert_eq!(
            config.llm_config.generation_config.claude_cache_ttl(),
            Some(AnthropicCacheTtl::OneHour)
        );
        assert_eq!(opus.describe(), "claude-opus-5-5 (xhigh effort, 1h cache)");
        // On OpenAI it is the 12-hour cache.
        let sol = ModelSettings {
            cache_1h: true,
            ..model("sol", false)
        };
        let config = worker_config(&AgentSettings::for_test(&sol, &sol)).unwrap();
        assert_eq!(
            config.llm_config.generation_config.long_prompt_cache,
            Some(true)
        );
        assert_eq!(sol.describe(), "gpt-6.2-sol (xhigh effort, 12h cache)");
    }

    /// With every worker on the session's model, the main agent learns what
    /// the long cache is there and what it costs to write, and the ChatGPT
    /// login's fixed cache.
    #[test]
    fn the_worker_cache_paragraph_names_each_routes_caches_and_costs() {
        let paragraph = |name: &str, long: bool, auth: Option<OpenAiAuth>| {
            let worker = ModelSettings {
                cache_1h: long,
                ..model(name, false)
            };
            let mut settings = AgentSettings::for_test(&worker, &worker);
            settings.providers = Box::leak(Box::new(providers::Setup::new(auth)));
            cache_paragraph(&settings)
        };
        let sol = paragraph("sol", true, Some(OpenAiAuth::ApiKey));
        assert!(
            sol.contains("for 30 minutes after its last step, or 12 hours with a long cache"),
            "{sol}"
        );
        assert!(
            sol.contains("2.5 times the input price instead of 1.25 times"),
            "{sol}"
        );
        assert!(sol.contains("The default is `long`."), "{sol}");
        let opus = paragraph("opus", false, None);
        assert!(
            opus.contains("for 5 minutes after its last step, or an hour with a long cache"),
            "{opus}"
        );
        assert!(opus.contains("twice the input price"), "{opus}");
        assert!(opus.contains("The default is `short`."), "{opus}");
        let chatgpt = paragraph("sol", false, Some(OpenAiAuth::ChatGpt));
        assert!(
            chatgpt.contains("ChatGPT's cache, which no setting changes"),
            "{chatgpt}"
        );
        assert_eq!(
            paragraph("gpt-5.5-2026-04-23", false, Some(OpenAiAuth::ApiKey)),
            ""
        );
    }

    #[test]
    fn who_chooses_the_workers_models_has_three_names() {
        assert_eq!(ModelChoice::default(), ModelChoice::Agent);
        for choice in ModelChoice::ALL {
            assert_eq!(ModelChoice::parse(choice.name()), Some(choice));
            assert_eq!(
                ModelChoice::parse(&choice.name().to_uppercase()),
                Some(choice)
            );
            assert!(choice.about().ends_with('.'));
        }
        assert_eq!(ModelChoice::parse("everyone"), None);
        assert_eq!(
            serde_json::to_string(&ModelChoice::Profiles).unwrap(),
            "\"profiles\""
        );
    }

    #[test]
    fn model_settings_saved_without_the_cache_setting_still_load() {
        let old = r#"{"model":"claude-opus-5-5","effort":"xhigh","fast":false}"#;
        let settings: ModelSettings = serde_json::from_str(old).unwrap();
        assert!(!settings.cache_1h);
        assert_eq!(serde_json::to_string(&settings).unwrap(), old);
    }

    #[test]
    fn aliases_and_ids_name_models_of_every_provider() {
        assert_eq!(resolve_model("opus").unwrap().id, "claude-opus-5-5");
        assert_eq!(resolve_model("Sol").unwrap().id, "gpt-6.2-sol");
        assert_eq!(resolve_model("Astra").unwrap().id, "gpt-6.3-astra");
        assert_eq!(resolve_model("gpt-6.2-astra").unwrap().id, "gpt-6.2-astra");
        assert_eq!(resolve_model("Terra").unwrap().id, "gpt-6.1-terra");
        assert_eq!(resolve_model("gemini").unwrap().id, "gemini-4-carbon");
        assert_eq!(resolve_model("Carbon").unwrap().id, "gemini-4-carbon");
        assert_eq!(resolve_model("argon").unwrap().id, "gemini-4-argon");
        assert_eq!(resolve_model("neon").unwrap().id, "gemini-4-neon");
        assert_eq!(resolve_model("helium").unwrap().id, "gemini-helium");
        assert_eq!(resolve_model("hydrogen").unwrap().id, "gemini-4-hydrogen");
        assert_eq!(resolve_model("flash").unwrap().id, "gemini-4-hydrogen");
        assert_eq!(
            resolve_model("claude-fable-5-1").unwrap().id,
            "claude-fable-5-1"
        );
        assert_eq!(
            resolve_model("gemini-3.5-flash").unwrap().provider,
            Provider::Google
        );
        assert!(resolve_model("no-such-model").is_err());
    }

    #[test]
    fn antigravity_agents_use_the_session_profile_and_keep_worker_settings() {
        let main = model("agy:neon", false);
        let worker = model("agy:sonnet", false);
        let api = model("neon", false);
        let dir = tempfile::tempdir().unwrap();
        let no_helper = AgentSettings::for_test(&main, &worker);
        assert_eq!(
            main_config(&no_helper).unwrap_err(),
            crate::antigravity::UNSUPPORTED_HOST
        );
        let mut providers = providers::Setup::new(None);
        providers.antigravity.helper_command = Some(arko_ai::antigravity::HelperCommand {
            program: std::env::current_exe().unwrap(),
            args: vec!["agy-helper".to_string()],
        });
        crate::antigravity::for_session(&mut providers.antigravity, dir.path());
        let settings = AgentSettings {
            providers: &providers,
            ..AgentSettings::for_test(&main, &worker)
        };
        let (main_config, worker_config) = (
            main_config(&settings).unwrap(),
            worker_config(&settings).unwrap(),
        );
        let chat_config = crate::chat::config(&settings).unwrap();
        for config in [&main_config, &worker_config, &chat_config] {
            assert!(config.runs_in_antigravity());
            assert!(!compacts(config));
            let agy = config.antigravity.as_ref().unwrap();
            let helper = agy.helper_command.as_ref().unwrap();
            assert_eq!(helper.program, std::env::current_exe().unwrap());
            assert_eq!(helper.args, ["agy-helper"]);
            assert_eq!(
                agy.profile_root.as_deref(),
                Some(dir.path().join("antigravity").as_path())
            );
        }
        assert_eq!(
            worker_config.antigravity.as_ref().unwrap().thought_level,
            Some(worker.effort.to_string())
        );
        let mut prior_api = self::worker_config(&AgentSettings::for_test(&api, &api)).unwrap();
        assert!(prior_api.antigravity.is_none());
        let setup =
            worker_setup(&worker, &providers, true, 200_000, false, NO_SKILL_CHOICE).unwrap();
        let mut saved = serde_json::to_value(setup).unwrap();
        let read: crew::WorkerSetup = serde_json::from_value(saved.clone()).unwrap();
        read.apply(&mut prior_api);
        assert!(prior_api.runs_in_antigravity());
        assert_eq!(prior_api.antigravity, worker_config.antigravity);
        saved.as_object_mut().unwrap().remove("antigravity");
        let old: crew::WorkerSetup = serde_json::from_value(saved).unwrap();
        assert!(old.antigravity.is_none());
    }

    /// Agents in Claude Code get Arko's own tools, served to it, and none of
    /// Claude Code's, because the command guard sees every command. Agents on other
    /// providers get no Claude Code settings.
    #[test]
    fn claude_code_agents_run_arko_s_tools_only() {
        let opus = model("cc:opus", false);
        let fable = model("cc:fable", false);
        let with = AgentSettings::for_test(&opus, &fable);
        for config in [main_config(&with).unwrap(), worker_config(&with).unwrap()] {
            assert!(config.runs_in_claude_code());
            let claude_code = config.claude_code.as_ref().unwrap();
            assert!(claude_code.replace_system_prompt);
            assert_eq!(claude_code.env["ANTHROPIC_API_KEY"], "");
            let tools = &config.tool_config.available_tool_names;
            assert!(tools.iter().any(|name| name == SHELL_TOOL_NAME));
            assert!(
                !tools
                    .iter()
                    .any(|name| arko_agents::claude_code::is_built_in_tool(name)),
                "{tools:?}"
            );
            assert!(config.validate().is_ok());
        }
        let main = main_config(&with).unwrap();
        assert_eq!(main.llm_config.model.id, "claude-opus-5-5");
        // (The main agent that chooses the models hears when to pick which
        // cache, and `worker_options` tells it each model's.)
        assert!(
            main.instructions
                .contains("Set `cache` to `long` for a worker")
        );
        assert!(!main.instructions.contains("an hour after"));
        // With every worker on the session's model, the main agent hears of
        // its cache.
        let session = AgentSettings {
            worker_models: ModelChoice::Session,
            ..AgentSettings::for_test(&opus, &fable)
        };
        let main = main_config(&session).unwrap();
        assert!(
            main.instructions.contains("A worker runs in Claude Code"),
            "{}",
            main.instructions
        );
        let worker = worker_config(&with).unwrap();
        assert_eq!(worker.llm_config.model.id, "claude-fable-5-2");

        let api = model("opus", false);
        let config = main_config(&AgentSettings::for_test(&api, &opus)).unwrap();
        assert!(config.claude_code.is_none());
        assert!(
            worker_config(&AgentSettings::for_test(&api, &opus))
                .unwrap()
                .claude_code
                .is_some()
        );
    }

    /// Claude Code reminds an agent that the user hasn't heard from it in a
    /// while. A worker's user is its lead, who reads `message_agent`, and
    /// workers took the reminder as a request for a note to the user. It is
    /// off for the workers, in the configuration and in the setup a run
    /// starts with, and the main agent keeps it.
    #[test]
    fn claude_code_workers_get_no_silent_turn_reminder() {
        const REMINDER: &str = "CLAUDE_CODE_SILENT_TURN_REMINDER";
        let opus = model("cc:opus", false);
        let with = AgentSettings::for_test(&opus, &opus);
        let main = main_config(&with).unwrap();
        let worker = worker_config(&with).unwrap();
        let main_env = &main.claude_code.as_ref().unwrap().env;
        let worker_env = &worker.claude_code.as_ref().unwrap().env;
        assert!(!main_env.contains_key(REMINDER), "{main_env:?}");
        assert_eq!(worker_env[REMINDER], "0");
        // The rest of the settings are the main agent's.
        let mut rest = worker_env.clone();
        rest.remove(REMINDER);
        assert_eq!(&rest, main_env);
        let started =
            worker_setup(&opus, with.providers, true, 200_000, true, NO_SKILL_CHOICE).unwrap();
        assert_eq!(started.claude_code.unwrap().env[REMINDER], "0");
        // A model on another provider has no Claude Code settings to add to.
        let api = model("opus", false);
        let setup =
            worker_setup(&api, with.providers, true, 200_000, true, NO_SKILL_CHOICE).unwrap();
        assert!(setup.claude_code.is_none());
    }

    /// Agents in Claude Code compact at the handover size by default, and
    /// agents on the other providers hand over there. With `cc_compact`
    /// off, the agents in Claude Code hand over too, at the same size.
    #[test]
    fn claude_code_agents_compact_and_others_hand_over() {
        let cc = model("cc:opus", false);
        let api = model("opus", false);
        let mixed = AgentSettings::for_test(&cc, &api);
        assert!(mixed.cc_compact, "the default");
        let main = main_config(&mixed).unwrap();
        assert!(compacts(&main));
        assert_eq!(main.handover.unwrap().at_input_tokens, Some(200_000));
        let worker = worker_config(&mixed).unwrap();
        assert!(!compacts(&worker));
        assert!(!worker.handover.unwrap().compact_in_claude_code);
        let mixed = AgentSettings::for_test(&api, &cc);
        assert!(!compacts(&main_config(&mixed).unwrap()));
        assert!(compacts(&worker_config(&mixed).unwrap()));

        let off = AgentSettings {
            cc_compact: false,
            ..AgentSettings::for_test(&cc, &cc)
        };
        for config in [main_config(&off).unwrap(), worker_config(&off).unwrap()] {
            assert!(!compacts(&config));
            assert_eq!(config.handover.unwrap().at_input_tokens, Some(200_000));
            assert!(config.claude_code.is_some(), "still in Claude Code");
        }
    }

    /// With every worker on the session's worker model, its provider's cache
    /// gets a paragraph, meaning the `cache` choice where the model has a long cache
    /// (Claude, in Claude Code too, which uses an hour on a plan without one,
    /// and OpenAI on an API key), ChatGPT's 30 minutes, and nothing where
    /// Arko can't tell. Where the main agent chooses the
    /// models, `worker_options` tells it each model's cache instead.
    #[test]
    fn the_lead_hears_about_its_workers_caches_by_provider() {
        let lead = model("opus", false);
        let instructions = |worker: &ModelSettings, auth: Option<OpenAiAuth>| {
            let setup = providers::Setup::new(auth);
            let with = AgentSettings {
                providers: &setup,
                worker_models: ModelChoice::Session,
                ..AgentSettings::for_test(&lead, worker)
            };
            main_config(&with).unwrap().instructions
        };
        let openrouter_claude = model("openrouter:anthropic/claude-opus-5.5", false);
        assert!(instructions(&openrouter_claude, None).contains("`cache`"));
        let claude_code = instructions(&model("cc:opus", false), None);
        assert!(claude_code.contains("`cache` to `long`") && claude_code.contains("`short`"));
        assert!(claude_code.contains("Without `cache`, Claude Code uses an hour"));
        let sol = model("sol", false);
        let on_chatgpt = instructions(&sol, Some(OpenAiAuth::ChatGpt));
        assert!(on_chatgpt.contains("ChatGPT's cache, which no setting changes"));
        let on_key = instructions(&sol, Some(OpenAiAuth::ApiKey));
        assert!(
            !on_key.contains("ChatGPT's cache") && on_key.contains("or 12 hours with a long cache"),
            "an API key's cache isn't ChatGPT's"
        );
        let gemini = model("gemini", false);
        let text = instructions(&gemini, None);
        assert!(
            !text.contains("`cache`")
                && !text.contains("30 minutes")
                && !text.contains("an hour after")
        );
        // The main agent that chooses the models hears none of it.
        for worker in [&openrouter_claude, &sol, &model("cc:opus", false)] {
            let setup = providers::Setup::new(None);
            let with = AgentSettings {
                providers: &setup,
                ..AgentSettings::for_test(&lead, worker)
            };
            let text = main_config(&with).unwrap().instructions;
            assert!(
                !text.contains("30 minutes") && !text.contains("an hour after"),
                "{text}"
            );
            assert!(text.contains("Set `cache` to `long` for a worker"));
            assert!(text.contains("`worker_options`"));
        }
    }

    #[test]
    fn fast_mode_on_a_model_without_it_is_refused() {
        let opus = model("opus", true);
        let fable = model("fable", true);
        assert!(main_config(&AgentSettings::for_test(&opus, &opus)).is_ok());
        assert!(main_config(&AgentSettings::for_test(&fable, &fable)).is_ok());
        let fable = model("claude-fable-5-1", true);
        let error = main_config(&AgentSettings::for_test(&fable, &fable)).unwrap_err();
        assert!(error.contains("has no fast mode"), "{error}");
        let sol = model("sol", true);
        let config = main_config(&AgentSettings::for_test(&sol, &sol)).unwrap();
        assert_eq!(
            config.llm_config.generation_config.openai_service_tier,
            Some(OpenAIServiceTier::Fast)
        );
    }

    #[test]
    fn workers_are_offered_only_when_enabled() {
        let opus = model("opus", false);
        let mut with = AgentSettings::for_test(&opus, &opus);
        let offers = |config: &AgentConfig, tool: &str| {
            config
                .tool_config
                .available_tool_names
                .iter()
                .any(|name| name == tool)
        };
        let config = main_config(&with).unwrap();
        for tool in crew::LEAD_TOOL_NAMES {
            assert!(offers(&config, tool), "{tool}");
        }
        assert!(config.instructions.contains("At most 4 run at once."));
        let worker = worker_config(&with).unwrap();
        for tool in crew::WORKER_TOOL_NAMES {
            assert!(offers(&worker, tool), "{tool}");
            assert!(offers(&config, tool), "{tool}");
        }
        assert!(!offers(&worker, crew::START_AGENT));
        assert!(!offers(&worker, ASK_USER_TOOL_NAME));
        with.max_workers = NO_LIMIT;
        let config = main_config(&with).unwrap();
        assert!(config.instructions.contains("There is no limit"));
        with.max_workers = 0;
        let config = main_config(&with).unwrap();
        assert!(!offers(&config, crew::START_AGENT));
        assert!(!config.instructions.contains("# Workers"));
        assert!(offers(&config, ASK_USER_TOOL_NAME));
    }

    /// The main agent hears how to choose a worker's model as the setting
    /// lets it, and the profiles the session started with by name.
    #[test]
    fn the_lead_is_told_what_it_may_choose_for_its_workers() {
        let opus = model("opus", false);
        let profiles = vec![
            ProfileName {
                name: "3d-judge".into(),
                model: Some("sol".into()),
            },
            ProfileName {
                name: "plain".into(),
                model: None,
            },
        ];
        let text = |choice: ModelChoice, profiles: &[ProfileName]| {
            let with = AgentSettings {
                worker_models: choice,
                profiles,
                ..AgentSettings::for_test(&opus, &opus)
            };
            main_config(&with).unwrap().instructions
        };
        let agent = text(ModelChoice::Agent, &profiles);
        assert!(agent.contains(CHOOSING) && agent.contains(SAVING));
        assert!(agent.contains(
            "The profiles when this session started were `3d-judge` (sol) and `plain`. `worker_options` lists the current ones."
        ));
        let chosen = text(ModelChoice::Profiles, &profiles);
        assert!(chosen.contains(PROFILES_ONLY) && !chosen.contains(CHOOSING));
        assert!(!chosen.contains("save_worker_profile") && chosen.contains("`3d-judge` (sol)"));
        let session = text(ModelChoice::Session, &profiles);
        assert!(!session.contains("worker_options") && !session.contains("`3d-judge`"));
        // No profiles, nothing said of them.
        assert!(!text(ModelChoice::Agent, &[]).contains("The profiles when"));
        // The names are capped, as the indexes are.
        let many: Vec<ProfileName> = (0..23)
            .map(|n| ProfileName {
                name: format!("p{n}"),
                model: None,
            })
            .collect();
        let capped = text(ModelChoice::Agent, &many);
        assert!(capped.contains("`p19`, and 3 more. `worker_options` lists"));
        assert!(!capped.contains("`p20`"));
        // The main agent is told once that a worker can start workers, unless
        // every worker runs the session's model, which leaves them out.
        for text in [&agent, &chosen] {
            assert_eq!(text.matches(NESTING).count(), 1);
        }
        assert!(!session.contains("nested"));
        // One level leaves it out too, two to four put it in.
        for (depth, told) in [(1, false), (2, true), (3, true), (4, true)] {
            let with = AgentSettings {
                worker_depth: depth,
                ..AgentSettings::for_test(&opus, &opus)
            };
            let instructions = main_config(&with).unwrap().instructions;
            assert_eq!(instructions.contains(NESTING), told, "depth {depth}");
        }
    }

    /// The main agent hears how workers are paid for when it chooses their
    /// models, meaning the user's plans first, and under Ask before API that a
    /// worker billed per token waits for the user's OK. With every worker on
    /// the session's model it has nothing to choose, and hears nothing.
    #[test]
    fn the_lead_is_told_how_workers_are_paid_for() {
        let opus = model("opus", false);
        let text = |choice: ModelChoice, billing: WorkerBilling| {
            let with = AgentSettings {
                worker_models: choice,
                worker_billing: billing,
                ..AgentSettings::for_test(&opus, &opus)
            };
            main_config(&with).unwrap().instructions
        };
        for billing in WorkerBilling::ALL {
            for choice in [ModelChoice::Agent, ModelChoice::Profiles] {
                assert_eq!(
                    text(choice, billing)
                        .matches(billing_words(billing))
                        .count(),
                    1
                );
            }
            assert!(!text(ModelChoice::Session, billing).contains("billed per token"));
        }
        let ask = text(ModelChoice::Agent, WorkerBilling::Ask);
        assert!(ask.contains(
            "Prefer the models on the user's plans (`cc:` and `agy:` models or the ChatGPT login) when they do the job. A worker on a model billed per token starts only once the user allows it"
        ));
        assert!(
            text(ModelChoice::Agent, WorkerBilling::Plans).contains("billed per token is refused")
        );
        assert!(text(ModelChoice::Agent, WorkerBilling::Api).contains("cost the user money"));
    }

    /// What a worker that starts workers is told, meaning who reports to whom, when
    /// to wait and stop, that stopping it stops them, and what to do about
    /// worktrees. It names no tool the worker doesn't have.
    #[test]
    fn a_worker_that_starts_workers_is_told_what_it_needs() {
        let text = NESTED_INSTRUCTIONS;
        for needed in [
            "`start_agent`",
            "`wait_for_agents`",
            "`stop_agent`",
            "what your lead reads is your own report",
            "You can't report while they run",
            "Stopping you stops them.",
            "(`isolated: true`), commit what it needs first and merge its branch into yours before you report.",
        ] {
            assert!(text.contains(needed), "{needed}");
        }
        for tool in ["worker_options", "save_worker_profile"] {
            assert!(!text.contains(tool), "{tool}");
        }
        assert!(text.starts_with("# Workers of your own\n"));
    }

    /// The main agent is offered the profile tools with the lead's tools.
    /// A worker is offered neither them nor the start tools, whatever the
    /// settings say, because no worker starts workers yet.
    #[test]
    fn only_the_main_agent_is_offered_the_worker_tools() {
        let opus = model("opus", false);
        let main = main_config(&AgentSettings::for_test(&opus, &opus)).unwrap();
        let worker = worker_config(&AgentSettings::for_test(&opus, &opus)).unwrap();
        let offers = |config: &AgentConfig, tool: &str| {
            config
                .tool_config
                .available_tool_names
                .iter()
                .any(|name| name == tool)
        };
        for tool in [crew::WORKER_OPTIONS, crew::SAVE_WORKER_PROFILE] {
            assert!(offers(&main, tool), "{tool}");
            assert!(!offers(&worker, tool), "{tool}");
        }
        for tool in crew::NESTED_TOOL_NAMES {
            assert!(!offers(&worker, tool), "{tool}");
        }
        let mut deeper = AgentSettings::for_test(&opus, &opus);
        deeper.worker_models = ModelChoice::Agent;
        let worker = worker_config(&deeper).unwrap();
        assert!(
            crew::NESTED_TOOL_NAMES
                .iter()
                .all(|tool| !offers(&worker, tool))
        );
    }

    /// The file tools' configuration lets them read and write anywhere,
    /// and outside access decides their writes outside the working directory
    /// as the session runs (`outside`), so the configuration, which a
    /// resume needs unchanged, doesn't depend on it. The instructions say
    /// the rule without saying whether it is on.
    #[test]
    fn the_file_tools_write_where_outside_access_lets_them() {
        let opus = model("opus", false);
        let policy = |config: &AgentConfig, tool: &str| {
            config.tool_config.tool_specific_configs[tool]
                .out_of_workspace_path_policy
                .clone()
                .unwrap()
        };
        let with = AgentSettings::for_test(&opus, &opus);
        for config in [main_config(&with).unwrap(), worker_config(&with).unwrap()] {
            for tool in FILE_TOOL_NAMES {
                assert!(
                    config
                        .tool_config
                        .available_tool_names
                        .iter()
                        .any(|name| name == tool),
                    "{tool}"
                );
            }
            assert!(config.tool_config.read_file_line_ranges);
            for tool in FILE_TOOL_NAMES {
                assert_eq!(policy(&config, tool), PathSafetyPolicy::AutoApprove);
            }
            assert!(crate::outside::files_follow(&config));
            assert!(config.instructions.contains("`edit_file`"));
            assert!(!config.instructions.contains("apply_diff"));
            assert!(
                !config
                    .tool_config
                    .available_tool_names
                    .iter()
                    .any(|name| name == APPLY_DIFF_TOOL_NAME)
            );
            assert!(config.instructions.contains(
                "paths outside the working directory and temporary directories unless the user has turned on outside access"
            ));
            assert!(
                config
                    .instructions
                    .contains("The file tools' writes follow the same rules.")
            );
        }
    }

    /// The main agent reaches MCP servers through `mcp` in every session,
    /// and its instructions name the servers when there are any. A worker
    /// has `mcp` only when workers may reach a server. No conversation is
    /// offered a tool per MCP tool.
    #[test]
    fn mcp_index_and_skill_tools_reach_both_agents_with_their_instructions() {
        let opus = model("opus", false);
        let plain = AgentSettings::for_test(&opus, &opus);
        let has = |config: &AgentConfig, tool: &str| {
            config
                .tool_config
                .available_tool_names
                .iter()
                .any(|name| name == tool)
        };
        let main = main_config(&plain).unwrap();
        let worker = worker_config(&plain).unwrap();
        // (A worker gets it at its start, from the start hook.)
        assert!(has(&main, "mcp") && !has(&worker, "mcp"));
        for config in [main, worker] {
            assert!(config.skills_config.is_none());
            for section in ["# MCP servers", "# Skills", "# Search indexes"] {
                assert!(!config.instructions.contains(section), "{section}");
            }
        }
        let servers = ["github".to_string(), "sentry".to_string()];
        let folders = [std::path::PathBuf::from("/work/.claude/skills")];
        let with = AgentSettings {
            mcp_servers: &servers,
            mcp_for_workers: true,
            skill_folders: &folders,
            index_tools: &["index_search", "index_create"],
            ..AgentSettings::for_test(&opus, &opus)
        };
        let main = main_config(&with).unwrap();
        assert!(main.instructions.contains(
            "The `mcp` tool reaches MCP servers, programs that give you more tools (github and sentry when the session started). List a server's tools with action tools, then call the one you need. They act outside the command guard, so take the same care with what they change. To add a server, use action add, which the user approves."
        ));
        let worker = worker_config(&with).unwrap();
        assert!(worker.instructions.contains(
            "If you have the `mcp` tool, it reaches the MCP servers you were given, programs that give you more tools. List them with action servers"
        ));
        assert!(!worker.instructions.contains("action add"));
        assert!(has(&main, "mcp") && !has(&worker, "mcp"));
        for config in [main, worker] {
            assert!(
                !config
                    .tool_config
                    .available_tool_names
                    .iter()
                    .any(|name| name.starts_with("mcp__"))
            );
            for tool in ["shell", "index_search", "index_create"] {
                assert!(has(&config, tool), "{tool}");
            }
            let skills = config.skills_config.as_ref().unwrap();
            assert_eq!(skills.global_sources[0].path, "/work/.claude/skills");
            assert!(
                config
                    .instructions
                    .contains("from these folders: `/work/.claude/skills`")
            );
            assert!(config.instructions.contains("# Search indexes"));
        }
    }

    /// Both agents have the monitor tools, and are told to use them instead
    /// of polling, except with -p, where no one would hear the alerts. The
    /// main agent is told its alerts start a turn while it waits for the
    /// user, and a worker that its monitors stop when its run ends.
    #[test]
    fn both_agents_watch_commands_with_monitors_except_with_p() {
        let opus = model("opus", false);
        let session = AgentSettings::for_test(&opus, &opus);
        let one_shot = AgentSettings {
            monitors: false,
            ..AgentSettings::for_test(&opus, &opus)
        };
        for (settings, offered) in [(&session, true), (&one_shot, false)] {
            for (config, worker) in [
                (main_config(settings).unwrap(), false),
                (worker_config(settings).unwrap(), true),
            ] {
                let names = &config.tool_config.available_tool_names;
                for tool in MonitorTool::NAMES {
                    assert_eq!(names.iter().any(|name| name == tool), offered, "{tool}");
                }
                let told = |text: &str| config.instructions.contains(text);
                assert_eq!(told("Use `monitor_start` instead of polling"), offered);
                // Only the main agent waits for the user. A worker's
                // monitors stop with its run.
                assert_eq!(
                    told("start a turn while you wait for the user."),
                    offered && !worker
                );
                assert_eq!(
                    told("Your monitors stop when your run ends."),
                    offered && worker
                );
            }
        }
    }

    /// Both agents wait for a job or a monitor with `terminal_control wait`,
    /// and for workers and messages with `wait_for_agents`, whose waits end
    /// before the prompt cache lapses, rather than by running `sleep` in the
    /// shell. The main agent is told not to end its turn either, since an
    /// ended turn waits past the cache, and a main agent without workers
    /// isn't told about them.
    #[test]
    fn both_agents_wait_for_a_job_with_the_terminal_tool() {
        let opus = model("opus", false);
        let settings = AgentSettings::for_test(&opus, &opus);
        let alone = AgentSettings {
            max_workers: 0,
            ..settings
        };
        let no_monitors = AgentSettings {
            monitors: false,
            ..settings
        };
        let both = "When you have nothing to do but wait, wait with `terminal_control wait` for a job or a monitor and with `wait_for_agents` for workers and messages,";
        for (config, rule) in [
            (
                main_config(&settings).unwrap(),
                format!("{both} rather than with `sleep` or by ending your turn."),
            ),
            (
                main_config(&alone).unwrap(),
                "When you have nothing to do but wait for a job or a monitor, wait with `terminal_control wait`, rather than with `sleep` or by ending your turn.".to_string(),
            ),
            (
                worker_config(&settings).unwrap(),
                format!("{both} rather than with `sleep`."),
            ),
            (
                main_config(&no_monitors).unwrap(),
                "When you have nothing to do but wait, wait with `terminal_control wait` for a job and with `wait_for_agents`".to_string(),
            ),
        ] {
            assert!(
                config.instructions.contains(&rule),
                "{rule}\n{}",
                config.instructions
            );
            assert!(!config.instructions.contains("don't wait idly"));
            let names = &config.tool_config.available_tool_names;
            assert!(names.iter().any(|name| name == "terminal_control"));
        }
    }

    /// Both prompts keep `# Search indexes` light (without forcing `index_search`
    /// ahead of `rg`), while `index_search`'s description and optional `mode`
    /// parameter explain semantic, hybrid, and `rg` lexical usage once.
    #[tokio::test]
    async fn the_search_rule_is_deduplicated_between_prompts_and_tool() {
        let opus = model("opus", false);
        let indexes = [index::Known {
            name: "arko".into(),
            kind: "code",
            root: "/work/arko".into(),
            place: Some("the working directory"),
        }];
        let settings = AgentSettings {
            index_tools: crate::index::TOOL_NAMES,
            indexes: &indexes,
            ..AgentSettings::for_test(&opus, &opus)
        };
        for config in [
            main_config(&settings).unwrap(),
            worker_config(&settings).unwrap(),
        ] {
            let prompt = &config.instructions;
            assert!(prompt.contains(
                "Use `index_search` when searching indexed code or docs by meaning or for full definitions."
            ));
            assert!(!prompt.contains("begin every task with `index_search`"));
        }
        let temp = tempfile::tempdir().unwrap();
        let indexes = crate::index::Indexes::open(temp.path(), temp.path(), None, false).unwrap();
        let definition = indexes
            .tools()
            .into_iter()
            .find(|tool| tool.name() == "index_search")
            .unwrap()
            .definition();
        assert!(
            definition
                .description
                .contains("semantic search by meaning")
        );
        assert!(definition.description.contains("finding full definitions"));
        assert!(
            definition
                .description
                .contains("`rg`/grep is fine as the default")
        );
        let mode = definition
            .parameters
            .iter()
            .find(|param| param.name == "mode")
            .unwrap();
        assert!(!mode.required, "mode should default to hybrid");
        for rule in [
            "Default `hybrid`",
            "`semantic`",
            "`lexical`",
            "`rg`/grep is fine as the default",
        ] {
            assert!(mode.description.contains(rule), "{rule}");
        }
        indexes.shutdown().await;
    }

    /// `known_indexes` lists only indexes covering or inside the working
    /// directory plus a short count of the rest, and only adds the short
    /// `index_search` note when a local index is present.
    #[test]
    fn the_index_section_lists_only_local_indexes_and_count_of_rest() {
        let opus = model("opus", false);
        let plain = main_config(&AgentSettings::for_test(&opus, &opus)).unwrap();
        assert!(plain.instructions.contains("searching (prefer `rg`)"));

        let none = AgentSettings {
            index_tools: crate::index::TOOL_NAMES,
            ..AgentSettings::for_test(&opus, &opus)
        };
        let config = main_config(&none).unwrap();
        assert!(config.instructions.contains("searching (prefer `rg`)"));
        assert!(
            !config
                .instructions
                .contains("Use `index_search` when searching indexed code")
        );
        assert!(config.instructions.contains(
            "No index covers the working directory (there were no indexes when this session started)."
        ));

        let known = |name: &str, root: &str, place: Option<&'static str>| index::Known {
            name: name.into(),
            kind: "code",
            root: root.into(),
            place,
        };
        let indexes = [
            known("arko", "/work/arko", Some("the working directory")),
            known("arko_framework", "/work/arko_framework", None),
        ];
        let with = AgentSettings {
            indexes: &indexes,
            ..none
        };
        let section = "# Search indexes\nUse `index_search` when searching indexed code or docs by meaning or for full definitions.\n\nIndexes for this working directory:\n- `arko`: code, `/work/arko` (the working directory)\nPlus 1 other index (`index_status` lists them).\n";
        assert!(main_config(&with).unwrap().instructions.contains(section));
        // Unrelated indexes aren't dumped by name, and worktrees resolve automatically.
        assert!(
            !main_config(&with)
                .unwrap()
                .instructions
                .contains("arko_framework")
        );
        assert!(
            !worker_config(&with)
                .unwrap()
                .instructions
                .contains("worktree of your own, no index")
        );

        let many: Vec<index::Known> = (0..INDEXES_NAMED + 3)
            .map(|n| known(&format!("i{n:02}"), &format!("/work/i{n:02}"), None))
            .collect();
        let config = main_config(&AgentSettings {
            indexes: &many,
            ..none
        })
        .unwrap();
        assert!(!config.instructions.contains("`i00`"));
        assert!(config.instructions.contains(
            "# Search indexes\nNo index covers the working directory, so `index_search` can't search it. Search it with `rg`, or create its index with `index_create` first.\nPlus 23 other indexes (`index_status` lists them).\n"
        ));
        // Said only when no index is the working directory, holds it, or
        // lies in it.
        for place in ["holds the working directory", "in the working directory"] {
            let indexes = [
                known("arko", "/work/arko", None),
                known("x", "/x", Some(place)),
            ];
            let config = main_config(&AgentSettings {
                indexes: &indexes,
                ..none
            })
            .unwrap();
            assert!(
                !config
                    .instructions
                    .contains("No index covers the working directory"),
                "{place}"
            );
            assert!(
                config
                    .instructions
                    .contains("Plus 1 other index (`index_status` lists them)."),
                "{place}"
            );
        }
    }

    /// What a tool's description says (how it behaves and how to call it)
    /// isn't said again in the instructions, which say when to use which
    /// tool. A worker's report is described once, by `complete_task`'s
    /// summary.
    #[test]
    fn the_instructions_leave_what_the_tools_say_to_the_tools() {
        let opus = model("opus", false);
        let with = AgentSettings {
            index_tools: crate::index::TOOL_NAMES,
            ..AgentSettings::for_test(&opus, &opus)
        };
        for text_replies in [true, false] {
            let main = main_config(&AgentSettings {
                text_replies,
                ..with
            })
            .unwrap();
            let worker = worker_config(&with).unwrap();
            for config in [&main, &worker] {
                for told_by_a_tool in [
                    "`cwd`",
                    "job ID",
                    "`start_line`",
                    "changes nothing",
                    "waits for their answer",
                    "returns its definition whole",
                    "`detail: brief`",
                    "kept current",
                    "reads it at its next step",
                    "start several in one response",
                    "doesn't see this conversation",
                    "your lead never sees it",
                    "cache lapses",
                    "wait_ms",
                ] {
                    assert!(
                        !config.instructions.contains(told_by_a_tool),
                        "{told_by_a_tool}: {}",
                        config.instructions
                    );
                }
            }
        }
        let worker = worker_config(&with).unwrap();
        let summary = worker.complete_task_summary_prompt_override.unwrap();
        assert!(summary.contains("the only thing it sees of your work"));
        assert!(summary.contains("file paths and line numbers"));
        assert!(!worker.instructions.contains("complete_task"));
        // Named once, as the way to the lead.
        assert_eq!(worker.instructions.matches("message_agent").count(), 1);
    }

    /// A resumed session builds the same configuration, which the
    /// workflow requires of a task it resumes.
    #[test]
    fn the_same_settings_build_the_same_configuration() {
        let opus = model("opus", false);
        let first =
            serde_json::to_value(main_config(&AgentSettings::for_test(&opus, &opus)).unwrap())
                .unwrap();
        let second =
            serde_json::to_value(main_config(&AgentSettings::for_test(&opus, &opus)).unwrap())
                .unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn claude_models_hand_over_at_950k_chatgpt_below_its_limit_and_others_at_200k() {
        // By API key and in Claude Code, the most /handover-at takes, which
        // is 95% of what the model accepts and 950k on the 1M models.
        let opus = resolve_model("opus").unwrap();
        let in_cc = resolve_model("cc:opus").unwrap();
        for claude in [&opus, &in_cc] {
            assert_eq!(
                default_handover(claude, None, &arko_ai::ChatGptWindows::default()),
                CLAUDE_HANDOVER
            );
            assert_eq!(
                default_handover(claude, None, &arko_ai::ChatGptWindows::default()),
                max_handover(claude, None, &arko_ai::ChatGptWindows::default()).unwrap()
            );
            let mut small = claude.clone();
            small.max_input_tokens = 200_000;
            assert_eq!(
                default_handover(&small, None, &arko_ai::ChatGptWindows::default()),
                190_000
            );
            let mut large = claude.clone();
            large.max_input_tokens = 2_000_000;
            assert_eq!(
                default_handover(&large, None, &arko_ai::ChatGptWindows::default()),
                CLAUDE_HANDOVER
            );
        }
        assert_eq!(
            default_handover(
                &opus,
                Some(OpenAiAuth::ChatGpt),
                &arko_ai::ChatGptWindows::default()
            ),
            CLAUDE_HANDOVER
        );
        let astra = resolve_model("astra").unwrap();
        // On the ChatGPT backend's 272k, not the API's limit, which an API
        // key has. Codex compacts at 90% of it, 244,800, and the room is
        // below that.
        assert!(astra.max_input_tokens > 272_000);
        assert_eq!(
            default_handover(
                &astra,
                Some(OpenAiAuth::ChatGpt),
                &arko_ai::ChatGptWindows::default()
            ),
            222_800
        );
        assert_eq!(
            default_handover(
                &astra,
                Some(OpenAiAuth::ApiKey),
                &arko_ai::ChatGptWindows::default()
            ),
            200_000
        );
        // Sol and Terra take 500k on the ChatGPT login, as Codex's catalog
        // says, where Codex compacts at 450k.
        let sol = resolve_model("sol").unwrap();
        for name in ["sol", "gpt-6.1-sol", "terra"] {
            let model = resolve_model(name).unwrap();
            assert_eq!(
                default_handover(
                    &model,
                    Some(OpenAiAuth::ChatGpt),
                    &arko_ai::ChatGptWindows::default()
                ),
                428_000,
                "{name}"
            );
        }
        assert_eq!(
            default_handover(
                &sol,
                Some(OpenAiAuth::ApiKey),
                &arko_ai::ChatGptWindows::default()
            ),
            200_000
        );
        // Off Claude, never past 80% of what the model accepts, and on the
        // ChatGPT login the room below where Codex compacts.
        let mut small = sol.clone();
        small.max_input_tokens = 200_000;
        assert_eq!(
            default_handover(
                &small,
                Some(OpenAiAuth::ApiKey),
                &arko_ai::ChatGptWindows::default()
            ),
            160_000
        );
        small.max_input_tokens = 128_000;
        assert_eq!(
            default_handover(
                &small,
                Some(OpenAiAuth::ChatGpt),
                &arko_ai::ChatGptWindows::default()
            ),
            93_200
        );
        // The largest size /handover-at takes, which is 95% of what the model
        // accepts, on Claude Code too, and of what the ChatGPT login takes.
        assert_eq!(
            max_handover(&opus, None, &arko_ai::ChatGptWindows::default()),
            Some(950_000)
        );
        let cc = resolve_model("cc:opus").unwrap();
        assert_eq!(cc.provider, Provider::ClaudeCode);
        assert_eq!(
            max_handover(&cc, None, &arko_ai::ChatGptWindows::default()),
            Some(950_000)
        );
        let mut small = opus.clone();
        small.max_input_tokens = 200_000;
        assert_eq!(
            max_handover(&small, None, &arko_ai::ChatGptWindows::default()),
            Some(190_000)
        );
        assert_eq!(
            max_handover(
                &astra,
                Some(OpenAiAuth::ChatGpt),
                &arko_ai::ChatGptWindows::default()
            ),
            Some(258_400)
        );
        assert_eq!(
            max_handover(
                &sol,
                Some(OpenAiAuth::ChatGpt),
                &arko_ai::ChatGptWindows::default()
            ),
            Some(475_000)
        );
        assert_eq!(
            max_handover(
                &Model::openrouter("a/b"),
                None,
                &arko_ai::ChatGptWindows::default()
            ),
            None
        );

        let mut main = model("opus", false);
        main.handover_at = Some(default_handover(
            &opus,
            None,
            &arko_ai::ChatGptWindows::default(),
        ));
        let worker = model("sol", false);
        let settings = AgentSettings::for_test(&main, &worker);
        let handover = |config: &AgentConfig| config.handover.clone().unwrap().at_input_tokens;
        assert_eq!(handover(&main_config(&settings).unwrap()), Some(950_000));
        // A session saved before it was set per model uses its own size.
        assert_eq!(handover(&worker_config(&settings).unwrap()), Some(200_000));
    }

    /// No model's default handover size is above the most `/handover-at`
    /// takes for it, on any way of reaching it, since the runtime caps the
    /// size there and an agent would hand over before the size it was told.
    #[test]
    fn every_default_handover_is_within_its_maximum() {
        let mut models: Vec<Model> = Model::all();
        models.extend(Model::list(Provider::ClaudeCode));
        for (slug, limit) in [
            ("anthropic/claude-opus-5.5", 1_000_000),
            ("openai/gpt-6.2-sol", 1_050_000),
            ("acme/small", 128_000),
            ("acme/unknown", 0),
        ] {
            let mut on_openrouter = Model::openrouter(slug);
            on_openrouter.max_input_tokens = limit;
            models.push(on_openrouter);
        }
        for model in &models {
            for auth in [None, Some(OpenAiAuth::ApiKey), Some(OpenAiAuth::ChatGpt)] {
                let default = default_handover(model, auth, &arko_ai::ChatGptWindows::default());
                if let Some(most) = max_handover(model, auth, &arko_ai::ChatGptWindows::default()) {
                    assert!(
                        default <= most,
                        "{} {auth:?}: {default} is above {most}",
                        model.id
                    );
                }
            }
        }
    }

    /// On the ChatGPT login, every OpenAI model's handover, report included,
    /// ends before Codex would compact the conversation, at 90% of what the
    /// login takes, with its window at its default or raised to its most.
    #[test]
    fn chatgpt_handovers_end_before_codex_compacts() {
        let openai = Model::list(Provider::OpenAI);
        assert!(!openai.is_empty());
        let raised = ChatGptWindows::new();
        for model in &openai {
            raised.set(
                &model.id,
                Some(arko_ai::chatgpt_oauth_window(&model.id).max),
            );
        }
        for windows in [ChatGptWindows::new(), raised] {
            for model in &openai {
                let takes = windows.effective_max_input_tokens(model, true).unwrap();
                let default = default_handover(model, Some(OpenAiAuth::ChatGpt), &windows);
                assert!(
                    default + CHATGPT_HANDOVER_ROOM <= takes / 10 * 9,
                    "{}: {default} of {takes}",
                    model.id
                );
                let most = max_handover(model, Some(OpenAiAuth::ChatGpt), &windows).unwrap();
                assert!(default <= most, "{}: {default} above {most}", model.id);
            }
        }
    }

    /// A window raised on the ChatGPT login moves the default handover size
    /// as it moves Codex's compaction point, and the most `/handover-at`
    /// takes. An API key's sizes stay as they were.
    #[test]
    fn a_raised_chatgpt_window_moves_the_handover_sizes() {
        let windows = ChatGptWindows::new();
        windows.set("gpt-6-astra", Some(872_000));
        windows.set("gpt-6.1-sol", Some(600_000));
        let chatgpt = Some(OpenAiAuth::ChatGpt);
        let astra = resolve_model("gpt-6-astra").unwrap();
        assert_eq!(default_handover(&astra, chatgpt, &windows), 762_800);
        assert_eq!(max_handover(&astra, chatgpt, &windows), Some(828_400));
        let sol = resolve_model("gpt-6.1-sol").unwrap();
        assert_eq!(default_handover(&sol, chatgpt, &windows), 518_000);
        assert_eq!(max_handover(&sol, chatgpt, &windows), Some(570_000));
        // Another model, and the same model by API key, keep theirs.
        let luna = resolve_model("gpt-6-luna").unwrap();
        assert_eq!(default_handover(&luna, chatgpt, &windows), 222_800);
        let api_key = Some(OpenAiAuth::ApiKey);
        assert_eq!(default_handover(&astra, api_key, &windows), 200_000);
        assert_eq!(max_handover(&astra, api_key, &windows), Some(875_900));
    }

    /// With text replies, the lead ends its turns with a reply in text. It
    /// has no `complete_task`, nor the summary's description, and its
    /// instructions say how its turn ends. It answers mid-turn with
    /// `message_user`, as without them. The workers keep `complete_task`.
    #[test]
    fn with_text_replies_the_lead_ends_its_turns_with_a_reply() {
        let opus = model("opus", false);
        let replying = AgentSettings {
            text_replies: true,
            ..AgentSettings::for_test(&opus, &opus)
        };
        let config = main_config(&replying).unwrap();
        assert!(config.tool_config.text_reply_ends_task);
        assert!(config.tool_config.ends_task_with_text());
        let offered = config.tool_config.offered_tool_names();
        assert!(!offered.contains(arko_agents::builtins::COMPLETE_TASK_TOOL_NAME));
        for present in [ASK_USER_TOOL_NAME, crate::message::MESSAGE_USER] {
            assert!(offered.contains(present), "{present}");
        }
        assert!(config.complete_task_summary_prompt_override.is_none());
        let instructions = &config.instructions;
        assert!(instructions.contains("When you're done, reply without calling a tool."));
        assert!(instructions.contains("answer it with `message_user` and carry on with your work"));
        assert!(instructions.contains("Only a response without a tool call ends your turn"));
        for gone in [
            "complete_task",
            "Every response of yours must call a tool",
            "in text beside your next tool call",
        ] {
            assert!(!instructions.contains(gone), "{gone}");
        }
        let worker = worker_config(&replying).unwrap();
        assert!(!worker.tool_config.ends_task_with_text());
        assert!(
            worker
                .tool_config
                .offered_tool_names()
                .contains(arko_agents::builtins::COMPLETE_TASK_TOOL_NAME)
        );
        assert!(worker.complete_task_summary_prompt_override.is_some());
        // Without them, the lead is as it was.
        let calling = main_config(&AgentSettings::for_test(&opus, &opus)).unwrap();
        assert!(!calling.tool_config.ends_task_with_text());
        assert!(calling.complete_task_summary_prompt_override.is_some());
        assert!(
            calling
                .instructions
                .contains("Every response of yours must call a tool")
        );
    }

    /// Both ways of replying tell the lead that the user may not see its
    /// thinking, and that text beside its calls reaches them but can slip
    /// into thinking, so an answer goes in `message_user` or the reply, the
    /// reply when the turn ends anyway. A lead in Claude Code once answered
    /// notes in its thinking alone, even with no text beside its call. Leads
    /// also sent a message and then repeated it in their reply.
    #[test]
    fn the_lead_is_told_its_thinking_may_not_reach_the_user() {
        let opus = model("opus", false);
        let replying = main_config(&AgentSettings {
            text_replies: true,
            ..AgentSettings::for_test(&opus, &opus)
        })
        .unwrap();
        let never = "The user may not see your thinking. In Claude Code (cc: models) and on the ChatGPT login they see none of it, and through the providers' APIs at most a summary.";
        let goes = "Text beside your calls reaches them too, but text meant for them can slip into your thinking, so an answer to them goes in `message_user` or your reply.";
        let ending = "answer it with `message_user` and carry on with your work, or in your reply if your turn is ending anyway.";
        let repeat = "Never repeat in your reply, or beside a call, what a message already said.";
        let calling = main_config(&AgentSettings::for_test(&opus, &opus)).unwrap();
        for config in [&replying, &calling] {
            for said in [never, goes, ending, repeat] {
                assert_eq!(config.instructions.matches(said).count(), 1, "{said}");
            }
        }
        // Workers answer the lead, which sees their messages and reports.
        let worker = worker_config(&AgentSettings::for_test(&opus, &opus)).unwrap();
        assert!(
            !worker
                .instructions
                .contains("The user may not see your thinking")
        );
        assert!(
            worker
                .instructions
                .contains("which is how it hears from you before your report")
        );
        assert!(worker.instructions.contains(
            "Text written only in your thinking may never reach anyone, and a long wait is where that is most likely."
        ));
    }

    #[test]
    fn the_lead_uses_ask_user_for_decisions_without_duplicating_the_tool_description() {
        let opus = model("opus", false);
        let question = "When you need the user to decide something (a choice between approaches with real trade-offs, missing information only they have), ask with `ask_user`.";
        for text_replies in [true, false] {
            let config = main_config(&AgentSettings {
                text_replies,
                ..AgentSettings::for_test(&opus, &opus)
            })
            .unwrap();
            assert!(config.tool_config.async_questions);
            assert!(config.instructions.contains(question));
            assert!(
                config
                    .instructions
                    .contains("Don't re-ask a question that is still open.")
            );
            assert!(!config.instructions.contains("Pass `wait: true` only"));
        }
    }

    /// A note can end the lead's `wait_for_agents` early, and the lead is told
    /// to answer it before it waits again, in both modes. Without workers
    /// there is no wait to tell it of.
    #[test]
    fn the_lead_is_told_to_answer_a_note_that_cut_a_wait_short() {
        let opus = model("opus", false);
        let said = "A note can also end a `wait_for_agents` call early. Answer it with `message_user` before you wait again, as waiting again without answering is a mistake.";
        for text_replies in [true, false] {
            let settings = AgentSettings {
                text_replies,
                max_workers: NO_LIMIT,
                ..AgentSettings::for_test(&opus, &opus)
            };
            let config = main_config(&settings).unwrap();
            assert_eq!(
                config.instructions.matches(said).count(),
                1,
                "{text_replies}"
            );
            let alone = AgentSettings {
                max_workers: 0,
                ..settings
            };
            let config = main_config(&alone).unwrap();
            assert!(
                !config.instructions.contains("wait_for_agents"),
                "{text_replies}"
            );
        }
    }

    #[test]
    fn only_the_lead_keeps_notes() {
        let opus = model("opus", false);
        let settings = AgentSettings::for_test(&opus, &opus);
        let has = |config: AgentConfig, name: &str| {
            config
                .tool_config
                .available_tool_names
                .iter()
                .any(|tool| tool == name)
        };
        for name in crate::kept_notes::TOOL_NAMES {
            assert!(has(main_config(&settings).unwrap(), name), "{name}");
            assert!(!has(worker_config(&settings).unwrap(), name), "{name}");
        }
        // The lead keeps a running status in one note, which it updates.
        let instructions = main_config(&settings).unwrap().instructions;
        for said in [
            "Keep a running status in one note and update it with `replaces`",
            "forget notes that no longer matter with `forget_note`",
            "The notes hold 16 KB in all.",
        ] {
            assert!(instructions.contains(said), "{said}");
        }
        assert!(
            !worker_config(&settings)
                .unwrap()
                .instructions
                .contains("keep_note")
        );
    }

    #[test]
    fn the_lead_answers_with_message_user_and_chooses_claude_workers_caches() {
        let opus = model("opus", false);
        let sol = model("sol", false);
        let config = main_config(&AgentSettings::for_test(&opus, &opus)).unwrap();
        let tools = &config.tool_config.available_tool_names;
        assert!(
            tools
                .iter()
                .any(|name| name == crate::message::MESSAGE_USER)
        );
        assert!(config.instructions.contains("`message_user`"));
        let chatgpt = providers::Setup::new(Some(OpenAiAuth::ChatGpt));
        let session = |worker| AgentSettings {
            worker_models: ModelChoice::Session,
            providers: &chatgpt,
            ..AgentSettings::for_test(&opus, worker)
        };
        let config = main_config(&session(&opus)).unwrap();
        assert!(config.instructions.contains("`cache`"), "Claude workers");
        let config = main_config(&session(&sol)).unwrap();
        assert!(!config.instructions.contains("`cache`"), "OpenAI workers");
        assert!(
            config
                .instructions
                .contains("for 30 minutes after its last step"),
            "ChatGPT's cache"
        );
    }

    /// A worker's instructions say, where they speak of the lead, that
    /// `message_user` is for replying to a user who wrote to the worker, and
    /// that everything else goes to the lead with `message_agent`, for key
    /// progress, questions, blockers, and results.
    /// Workers once sent routine steps to the user, which Claude Code's
    /// reminders that the user hadn't heard from them had asked for.
    #[test]
    fn a_worker_answers_the_user_with_message_user() {
        let opus = model("opus", false);
        let worker = worker_config(&AgentSettings::for_test(&opus, &opus)).unwrap();
        assert!(
            worker
                .tool_config
                .available_tool_names
                .iter()
                .any(|name| name == crate::message::MESSAGE_USER)
        );
        let instructions = &worker.instructions;
        let said = "Use `message_user` only to reply to the user after they write to you directly. Send everything else to your lead with `message_agent` (to `lead`), which is how it hears from you before your report. Send it key progress, a question that needs its answer, a blocker or a result, and leave out routine steps such as \"reading the files now\". Text written only in your thinking may never reach anyone, and a long wait is where that is most likely.";
        let at = instructions.find(said).expect("the paragraph");
        assert!(instructions.find("# The lead\n").unwrap() < at);
        assert!(at < instructions.find("# Tools\n").unwrap());
    }

    /// Under `--tools code` both agents are offered `run_code` and every
    /// other tool they have, and reach the tools code calls only from code,
    /// which their instructions say. The other settings reach none that way.
    #[test]
    fn under_code_the_agents_reach_the_tools_code_calls_only_from_code() {
        use crate::code_mode::{CODE_ONLY, RUN_CODE, Tools};
        let opus = model("opus", false);
        let settings = |tools| AgentSettings {
            tools,
            index_tools: crate::index::TOOL_NAMES,
            ..AgentSettings::for_test(&opus, &opus)
        };
        let code = settings(Tools::Code);
        let paragraph = "`read_file`, `list_files`, `index_search`, `index_status`, `shell`, `write_file`, and `edit_file` are reachable only from code. Call them with `run_code`, as its description shows, also for a single read, edit or command.\n\nUse `shell` for";
        for config in [main_config(&code).unwrap(), worker_config(&code).unwrap()] {
            let tools = &config.tool_config;
            assert!(config.validate().is_ok());
            let mut nested_only = tools.nested_only_tool_names.clone();
            nested_only.sort();
            let mut expected: Vec<String> = CODE_ONLY
                .iter()
                .filter(|name| **name != APPLY_DIFF_TOOL_NAME)
                .map(|name| name.to_string())
                .collect();
            expected.sort();
            assert_eq!(nested_only, expected);
            for name in CODE_ONLY {
                assert!(
                    !tools.available_tool_names.iter().any(|tool| tool == name),
                    "{name}"
                );
            }
            for name in [RUN_CODE, "index_create", "index_manage", "terminal_start"] {
                assert!(
                    tools.available_tool_names.iter().any(|tool| tool == name),
                    "{name}"
                );
            }
            assert!(config.instructions.contains(paragraph), "{}", config.name);
        }
        // Without indexes the paragraph names no index tool.
        let bare = AgentSettings {
            tools: Tools::Code,
            ..AgentSettings::for_test(&opus, &opus)
        };
        assert!(main_config(&bare).unwrap().instructions.contains(
            "`read_file`, `list_files`, `shell`, `write_file`, and `edit_file` are reachable only from code."
        ));
        for tools in [Tools::Classic, Tools::Both] {
            for config in [
                main_config(&settings(tools)).unwrap(),
                worker_config(&settings(tools)).unwrap(),
            ] {
                assert!(config.tool_config.nested_only_tool_names.is_empty());
                assert!(!config.instructions.contains("reachable only from code"));
                for name in [READ_FILE_TOOL_NAME, SHELL_TOOL_NAME, "index_search"] {
                    assert!(
                        config
                            .tool_config
                            .available_tool_names
                            .iter()
                            .any(|tool| tool == name),
                        "{name}"
                    );
                }
            }
        }
    }

    /// No tool code calls waits for the user's approval under any setting,
    /// so a call from code is never refused for want of one (the gate
    /// refuses a call that would wait). Every one runs without asking, and
    /// those with paths may take any path, where outside access decides.
    #[test]
    fn no_tool_code_calls_needs_approval() {
        use crate::code_mode::{CODE_ONLY, Tools};
        let opus = model("opus", false);
        let definitions = crate::code_mode::arko_definitions();
        for tools in Tools::ALL {
            let settings = AgentSettings {
                tools,
                index_tools: crate::index::TOOL_NAMES,
                ..AgentSettings::for_test(&opus, &opus)
            };
            for config in [
                main_config(&settings).unwrap(),
                worker_config(&settings).unwrap(),
            ] {
                let tools = &config.tool_config;
                // (Those of CODE_ONLY the agent has, offered or from code.)
                let has = |name: &str| {
                    tools.available_tool_names.iter().any(|tool| tool == name)
                        || tools.is_nested_only(name)
                };
                for name in CODE_ONLY.iter().filter(|name| has(name)) {
                    assert!(
                        definitions
                            .iter()
                            .any(|definition| definition.name == *name),
                        "{name} is judged"
                    );
                }
                for definition in definitions.iter().filter(|definition| {
                    CODE_ONLY.contains(&definition.name.as_str()) && has(&definition.name)
                }) {
                    assert!(tools.auto_approves(&definition.name), "{}", definition.name);
                    if definition
                        .parameters
                        .iter()
                        .any(|parameter| parameter.is_path)
                    {
                        assert_eq!(
                            tools.path_safety_policy(&definition.name),
                            PathSafetyPolicy::AutoApprove,
                            "{}",
                            definition.name
                        );
                    }
                }
            }
        }
    }
}
