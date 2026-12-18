//! The command line, with its flags (`Args`), and `run`, which opens the session
//! they ask for and runs it at the full screen, at the line prompt or with -p.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;

use crate::agents::Effort;
use crate::credentials::VOYAGE_KEY;
use crate::engine::{Engine, FrontEnd, RunEnd};
use crate::options::{Options, SessionChoice};
use crate::providers::OpenAiAuth;
use crate::shell::WindowsShell;
use crate::terminal::TerminalPrompter;
use crate::ui::Input;
use crate::{credentials, handover, index, project, remote, session, shell, term, tui, ui};

#[derive(Parser, Debug)]
#[command(
    name = "arko",
    version = crate::build_info::ID,
    about = "A general-purpose agent for the terminal",
    after_help = concat!("Reference: ", env!("CARGO_PKG_REPOSITORY"), "/blob/master/docs/cli.md")
)]
pub(crate) struct Args {
    /// Send one prompt and print the reply
    #[arg(short = 'p', long)]
    pub(crate) prompt: Option<String>,

    /// Model ID or alias (opus, sol, agy:neon)
    #[arg(short, long)]
    pub(crate) model: Option<String>,

    /// minimal, low, medium, high, xhigh (default), or max
    #[arg(short, long, value_enum, default_value_t = Effort::Xhigh, value_name = "LEVEL", hide_default_value = true, hide_possible_values = true)]
    pub(crate) effort: Effort,

    /// Use fast mode at extra cost
    #[arg(long)]
    pub(crate) fast: bool,

    /// Override the main model for workers
    #[arg(long, value_name = "MODEL")]
    pub(crate) worker_model: Option<String>,

    /// Worker effort (defaults to --effort)
    #[arg(long, value_enum, value_name = "LEVEL", hide_possible_values = true)]
    pub(crate) worker_effort: Option<Effort>,

    /// agent (default), profiles, or session
    #[arg(long, value_enum, value_name = "WHO", hide_possible_values = true)]
    pub(crate) worker_models: Option<crate::agents::ModelChoice>,

    /// Limit worker nesting (default: 2)
    #[arg(long, value_name = "1-4", value_parser = clap::value_parser!(u32).range(1..=4))]
    pub(crate) worker_depth: Option<u32>,

    /// Stop after N failed requests in a row (10 if omitted)
    #[arg(
        long,
        value_name = "N",
        num_args = 0..=1,
        default_missing_value = "10",
        value_parser = clap::value_parser!(u32).range(1..)
    )]
    pub(crate) worker_retry_cap: Option<u32>,

    /// Allow per-token billing (default: ask)
    #[arg(
        long,
        value_enum,
        value_name = "plans|ask|api",
        hide_possible_values = true
    )]
    pub(crate) worker_billing: Option<crate::billing::WorkerBilling>,

    /// Daily budget for starting API workers
    #[arg(long, value_name = "DOLLARS|on|off", value_parser = parse_api_budget)]
    pub(crate) api_budget: Option<ApiBudget>,

    /// Copy your messages to the parent agent
    #[arg(long = "message-copies", conflicts_with = "no_message_copies")]
    pub(crate) message_copies: bool,

    /// Leave the parent out (default)
    #[arg(long = "no-message-copies")]
    pub(crate) no_message_copies: bool,

    /// Use fast mode on another worker model
    #[arg(long)]
    pub(crate) worker_fast: bool,

    /// Cache prompts longer at extra cost
    #[arg(
        long = "long-cache",
        alias = "cache-1h",
        conflicts_with = "no_cache_1h"
    )]
    pub(crate) cache_1h: bool,

    /// Use the short prompt cache
    #[arg(long = "no-long-cache", alias = "no-cache-1h")]
    pub(crate) no_cache_1h: bool,

    /// End turns with text (interactive default)
    #[arg(long = "text-replies", conflicts_with = "no_text_replies")]
    pub(crate) text_replies: bool,

    /// Require complete_task (default with -p)
    #[arg(long = "no-text-replies")]
    pub(crate) no_text_replies: bool,

    /// Compact in Claude Code (default)
    #[arg(long = "cc-compact", conflicts_with = "no_cc_compact")]
    pub(crate) cc_compact: bool,

    /// Hand over to a fresh conversation
    #[arg(long = "no-cc-compact")]
    pub(crate) no_cc_compact: bool,

    /// Choose agent tools (default: classic)
    #[arg(
        long,
        value_enum,
        value_name = "classic|both|code",
        hide_possible_values = true
    )]
    pub(crate) tools: Option<crate::code_mode::Tools>,

    /// Disable all built-in skills
    #[arg(long = "no-builtin-skills")]
    pub(crate) no_builtin_skills: bool,

    /// Skip prose, ui-taste, or worker-choice
    #[arg(
        long = "no-builtin-skill",
        value_name = "NAME",
        value_delimiter = ',',
        hide_possible_values = true,
        value_parser = clap::builder::PossibleValuesParser::new(crate::builtin_skills::names()),
    )]
    pub(crate) no_builtin_skill: Vec<String>,

    /// one (default), both, or off
    #[arg(long, value_enum, value_name = "FILES", hide_possible_values = true)]
    pub(crate) project_instructions: Option<project::Files>,

    /// Give workers instructions (default)
    #[arg(
        long = "worker-project-instructions",
        conflicts_with = "no_worker_project_instructions"
    )]
    pub(crate) worker_project_instructions: bool,

    /// Give instructions only to the main agent
    #[arg(long = "no-worker-project-instructions")]
    pub(crate) no_worker_project_instructions: bool,

    /// Limit parallel workers (0 disables them)
    #[arg(long, value_name = "N")]
    pub(crate) workers: Option<u32>,

    /// Hand over at this token count (min 20k)
    #[arg(long, value_name = "SIZE", value_parser = handover::parse_tokens)]
    pub(crate) handover_at: Option<usize>,

    /// Allow changes outside the workspace
    #[arg(long)]
    pub(crate) allow_outside_workspace: bool,

    /// Background long calls (10m, off with -p)
    #[arg(long, value_name = "TIME|off", value_parser = shell::parse_background_after)]
    pub(crate) background_after: Option<u64>,

    /// Duration, auto (default), always, or off
    #[arg(long, value_name = "WHEN", value_parser = crate::monitors::parse_wakes)]
    pub(crate) monitor_wakes: Option<crate::monitors::Wakes>,

    /// Show thinking in full
    #[arg(long, conflicts_with = "hide_thinking")]
    pub(crate) show_thinking: bool,

    /// Skip requests for thinking text
    #[arg(long)]
    pub(crate) hide_thinking: bool,

    /// Set the working directory
    #[arg(short = 'C', long, value_name = "DIR")]
    pub(crate) workspace: Option<PathBuf>,

    /// Continue the last session here
    #[arg(short = 'c', long = "continue", conflicts_with = "resume")]
    pub(crate) continue_latest: bool,

    /// Resume a session from --sessions
    #[arg(short, long, value_name = "ID")]
    pub(crate) resume: Option<String>,

    /// List saved sessions and exit
    #[arg(long)]
    pub(crate) sessions: bool,

    /// Use a Codex auth.json for ChatGPT
    #[arg(long, value_name = "FILE")]
    pub(crate) codex_auth: Option<PathBuf>,

    /// Default for plain OpenAI names. Use chatgpt:sol or openai:sol to override it
    #[arg(
        long,
        value_enum,
        value_name = "chatgpt|api-key",
        hide_possible_values = true
    )]
    pub(crate) openai_auth: Option<OpenAiAuth>,

    /// Windows shell (default: powershell)
    #[arg(
        long,
        value_enum,
        value_name = "cmd|powershell",
        hide_possible_values = true
    )]
    pub(crate) shell: Option<WindowsShell>,

    /// Set up API keys and logins
    #[arg(long)]
    pub(crate) setup: bool,

    /// Add MCP servers from a file (repeatable)
    #[arg(long = "mcp-config", value_name = "FILE")]
    pub(crate) mcp_config: Vec<PathBuf>,

    /// Serve the web page (default: 127.0.0.1:8765)
    #[arg(
        long,
        value_name = "ADDR",
        num_args = 0..=1,
        default_missing_value = "127.0.0.1",
        conflicts_with = "prompt"
    )]
    pub(crate) remote: Option<String>,

    /// Use a line prompt instead of full screen
    #[arg(long, conflicts_with = "prompt")]
    pub(crate) repl: bool,

    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

#[derive(clap::Subcommand, Debug)]
pub(crate) enum Command {
    /// Index and search code and docs
    #[command(after_help = index::IndexCommand::REFERENCE)]
    Index {
        #[command(subcommand)]
        command: index::IndexCommand,
    },
    #[command(hide = true)]
    AgyHelper {
        #[arg(value_enum)]
        helper: crate::antigravity::Helper,
        path: PathBuf,
    },
}

/// `--api-budget`'s value is dollars, or none for `off`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ApiBudget(Option<f64>);

fn parse_api_budget(text: &str) -> Result<ApiBudget, String> {
    crate::billing::parse_budget(text).map(ApiBudget)
}

impl Args {
    /// The session these flags ask for.
    pub(crate) fn options(&self) -> Result<Options, String> {
        use std::io::IsTerminal;
        self.options_at(std::io::stdin().is_terminal() && std::io::stdout().is_terminal())
    }

    /// The session these flags ask for, with standard input and output a
    /// terminal or not (`terminal`).
    pub(crate) fn options_at(&self, terminal: bool) -> Result<Options, String> {
        let one_shot = self.prompt.is_some();
        Ok(Options {
            root: None,
            session: match (&self.resume, self.continue_latest) {
                (Some(id), _) => SessionChoice::Resume(id.clone()),
                (None, true) => SessionChoice::ContinueLatest,
                (None, false) => SessionChoice::New,
            },
            workspace: self.workspace.clone(),
            model: self.model.clone(),
            effort: self.effort,
            fast: self.fast,
            worker_model: self.worker_model.clone(),
            worker_effort: self.worker_effort,
            worker_fast: self.worker_fast,
            worker_models: self.worker_models,
            worker_depth: self.worker_depth,
            worker_retry_cap: self.worker_retry_cap,
            message_copies: flag(self.message_copies, self.no_message_copies),
            worker_billing: self.worker_billing,
            api_budget: self.api_budget.map(|ApiBudget(budget)| budget),
            cache_1h: flag(self.cache_1h, self.no_cache_1h),
            text_replies: flag(self.text_replies, self.no_text_replies),
            cc_compact: flag(self.cc_compact, self.no_cc_compact),
            tools: self.tools,
            builtin_skills: self.no_builtin_skills.then_some(false),
            builtin_skills_off: Some(self.no_builtin_skill.clone())
                .filter(|names| !names.is_empty()),
            project_instructions: self.project_instructions,
            worker_project_instructions: flag(
                self.worker_project_instructions,
                self.no_worker_project_instructions,
            ),
            workers: self.workers,
            handover_at: self.handover_at,
            workers_handover_at: None,
            allow_outside_workspace: self.allow_outside_workspace,
            background_after: self.background_after,
            monitor_wakes: self.monitor_wakes,
            show_thinking: self.show_thinking,
            hide_thinking: self.hide_thinking,
            codex_auth: self.codex_auth.clone(),
            openai_auth: self.openai_auth,
            shell: self.shell,
            mcp_config: self.mcp_config.clone(),
            mcp_config_required: true,
            remote: self.remote.as_deref().map(remote::parse_bind).transpose()?,
            remote_port_fallback: false,
            one_shot,
            // At the full screen or the line prompt.
            interactive: !one_shot && terminal,
            title: self.prompt.as_deref().map(|prompt| ui::cut(prompt, 80)),
            app: "arko",
            app_name: "Arko in a terminal",
            keys_place: None,
            shows_page_links: false,
            source: remote::Source::Terminal,
            mode: crate::session::Mode::Agent,
            chat_instructions: None,
            antigravity_helper: std::env::current_exe().ok().map(|program| {
                arko_ai::antigravity::HelperCommand {
                    program,
                    args: vec!["agy-helper".to_string()],
                }
            }),
            #[cfg(any(test, feature = "testing"))]
            client: None,
        })
    }
}

/// What a flag and its `--no-` form say, `None` when neither is given.
fn flag(on: bool, off: bool) -> Option<bool> {
    if on {
        Some(true)
    } else if off {
        Some(false)
    } else {
        None
    }
}

/// The `arko` command. It reads the command line, runs what it asks for,
/// and says how it ended.
pub fn cli_main() -> ExitCode {
    // Started as the code runner, for one run of `run_code`, it runs that
    // and exits.
    #[cfg(feature = "code-mode")]
    crate::code_mode::run_if_asked();
    let args = Args::parse();
    if let Some(Command::AgyHelper { helper, path }) = &args.command {
        return match helper.run(path) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("arko agy-helper: {error}");
                ExitCode::FAILURE
            }
        };
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("arko: {error}");
            return ExitCode::FAILURE;
        }
    };
    #[cfg(unix)]
    {
        spawn_end_on_signals(&runtime);
        end_when_stuck(END_GRACE);
    }
    let code = runtime.block_on(run(args));
    // A name a model is still being asked for ends with the process, and so
    // does the Claude Code it runs.
    crate::session_names::stop_all();
    // The line editor's thread may still be reading, in raw mode.
    term::restore();
    let code = match code {
        Ok(code) => code,
        Err(message) => {
            eprintln!("arko: {message}");
            ExitCode::FAILURE
        }
    };
    // Background jobs and stray tasks don't hold the process open.
    runtime.shutdown_timeout(Duration::from_secs(2));
    // What a task left behind at the shutdown didn't stop runs in a process
    // group of its own, which would outlive Arko.
    arko_agents::kill_stop_aware_commands();
    arko_agents::kill_terminal_jobs();
    arko_agents::kill_mcp_servers();
    // Again, last, since the line editor's thread may have gone back into raw
    // mode while the runtime shut down.
    term::restore();
    code
}

/// Installs the SIGTERM and SIGHUP handlers on `runtime` before returning and
/// spawns [`end_on_signals`] to wait on them.
#[cfg(unix)]
fn spawn_end_on_signals(runtime: &tokio::runtime::Runtime) {
    use tokio::signal::unix::{SignalKind, signal};
    let _entered = runtime.enter();
    let (Ok(terminate), Ok(hangup)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::hangup()),
    ) else {
        return;
    };
    runtime.spawn(end_on_signals(terminate, hangup));
}

/// A SIGTERM, or a SIGHUP when the terminal closes, ends Arko at once, as
/// their default does. The MCP servers and the commands it started run in
/// process groups of their own, so it ends them first.
#[cfg(unix)]
async fn end_on_signals(
    mut terminate: tokio::signal::unix::Signal,
    mut hangup: tokio::signal::unix::Signal,
) {
    let number = tokio::select! {
        _ = terminate.recv() => libc::SIGTERM,
        _ = hangup.recv() => libc::SIGHUP,
    };
    // As the usual end does. The line editor stops first, so that it can't
    // take the terminal back, and the terminal's modes come back last.
    ui::stop_reading();
    // The full-screen view's modes too (the alternate screen, the mouse,
    // focus, and paste reports, the keyboard protocol, the title, the
    // cursor), not only the line editor's. (It waits a moment for the
    // terminal to take them, with the runtime's other tasks moved off this
    // thread.)
    crate::blocking(tui::give_back_terminal);
    arko_agents::kill_stop_aware_commands();
    arko_agents::kill_terminal_jobs();
    arko_agents::kill_mcp_servers();
    term::restore();
    std::process::exit(128 + number);
}

pub(crate) async fn run(args: Args) -> Result<ExitCode, String> {
    // fin's data folder, made before the rename to Arko, becomes Arko's
    // before anything reads it (keys, sessions, indexes).
    if let Some(note) = session::move_fin_folder() {
        eprintln!("arko: {note}");
    }
    let root = session::data_root()?;
    if args.sessions {
        list_sessions(&root);
        return Ok(ExitCode::SUCCESS);
    }
    let can_ask = credentials::can_ask();
    if args.setup {
        if !can_ask {
            return Err("--setup needs a terminal".into());
        }
        tokio::task::spawn_blocking(|| credentials::setup(None))
            .await
            .map_err(|error| error.to_string())??;
    }
    if let Some(Command::Index { command }) = &args.command {
        return index::run_command(command.clone(), &root, credentials::var(VOYAGE_KEY)).await;
    }
    let options = args.options()?;
    let one_shot = options.one_shot;
    let prompter = Arc::new(TerminalPrompter::new(can_ask));
    let (mut engine, seam) = Engine::open(options, prompter.clone())
        .await
        .map_err(|error| error.to_string())?;
    let output = engine.output();
    // A Ctrl-C since the workflow started loading (when the line editor
    // isn't reading, because in raw mode it reads Ctrl-C as a key) is the session's.
    if let Some(mut interrupts) = prompter.take_interrupts() {
        let sender = seam.input.clone();
        tokio::spawn(async move {
            while interrupts.recv().await.is_some() {
                if sender.send(Input::Interrupt).is_err() {
                    break;
                }
            }
        });
    }
    // The full-screen view is the front end with a terminal (not with
    // --repl), and it reads the input itself. Else the line prompt reads it.
    let full_screen = !one_shot && !args.repl && tui::available();
    let mut prompt_shown = false;
    if !one_shot {
        term::save();
        if !full_screen
            && let Some(printer) = ui::spawn_input(
                seam.session.root.clone(),
                seam.input.clone(),
                Some(seam.keys.clone()),
                Some(seam.feed.clone()),
                Some(seam.details.clone()),
            )
        {
            output.attach(printer);
            prompt_shown = true;
        }
    }
    let session_id = seam.session.id.clone();
    let code = if let Some(prompt) = args.prompt.clone() {
        engine.front_end(FrontEnd::default());
        match engine.run_prompt(prompt).await {
            RunEnd::Answered | RunEnd::Quit | RunEnd::Reopen => ExitCode::SUCCESS,
            RunEnd::Stopped => ExitCode::from(130),
            RunEnd::Failed => ExitCode::FAILURE,
        }
    } else {
        let screen = full_screen
            .then(|| {
                tui::start(
                    tui::Setup {
                        feed: seam.feed.clone(),
                        details: seam.details.clone(),
                        meter: seam.meter.clone(),
                        input: seam.input.clone(),
                        requests: seam.requests.clone(),
                        root: seam.session.root.clone(),
                        session_dir: seam.session.dir.clone(),
                        workspace: seam.session.workspace.clone(),
                        handover_at: seam.handover_at,
                        show_thinking: seam.show_thinking,
                        banner: seam.banner,
                        keys: seam.keys.clone(),
                        pairing: seam.pairing.clone(),
                        quit_asks: seam.quit_asks,
                    },
                    &output,
                )
            })
            .flatten();
        prompt_shown |= full_screen;
        engine.front_end(FrontEnd {
            boxed_banner: screen.is_some(),
            asks_to_quit: screen.is_some(),
            asks_about_workers: false,
        });
        engine.run().await;
        if let Some(screen) = screen {
            screen.close().await;
        }
        ExitCode::SUCCESS
    };
    ui::stop_reading();
    engine.shutdown().await;
    // The prompt is still drawn, and its thread still reading. What is
    // printed from here goes straight to the terminal, below the prompt
    // line cleared and with the terminal's modes restored.
    output.detach();
    if prompt_shown {
        tokio::time::sleep(Duration::from_millis(30)).await;
        output.clear_line();
    }
    term::restore();
    output.line(&output.dim(&format!(
        "Session {session_id} saved. arko --resume {session_id} continues it."
    )));
    Ok(code)
}

/// How long the usual end has after a SIGTERM or a SIGHUP before the process
/// ends at once.
#[cfg(unix)]
const END_GRACE: Duration = Duration::from_secs(5);

/// The session's log, once it has one.
static LOG: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// How long a forced end waits for the terminal to take what gives it back.
#[cfg(unix)]
const RESET_WAIT: Duration = Duration::from_millis(500);

/// Ends the process `grace` ([`END_GRACE`]) after a SIGTERM or a SIGHUP when
/// the usual end ([`end_on_signals`]) hasn't. That end runs on the runtime,
/// which may be stuck, so this waits on a thread of its own, and it says so
/// in the session's log with a handle of its own.
#[cfg(unix)]
fn end_when_stuck(grace: Duration) {
    ends_after(&[libc::SIGTERM, libc::SIGHUP], grace, move |signal| {
        let name = if signal == libc::SIGHUP {
            "SIGHUP"
        } else {
            "SIGTERM"
        };
        if let Some(log) = LOG.get() {
            crate::watchdog::write(
                log,
                &format!(
                    "Arko didn't end within {} s of {name}, so it ended at once",
                    grace.as_secs()
                ),
            );
        }
        // The terminal first, with nothing that could wait on what is stuck.
        tui::give_back_terminal_at_once(RESET_WAIT);
        term::restore();
        arko_agents::kill_stop_aware_commands();
        arko_agents::kill_terminal_jobs();
        arko_agents::kill_mcp_servers();
        // SAFETY: ends the process without the destructors and the flush of
        // standard output, which may wait on what holds the runtime.
        unsafe { libc::_exit(128 + signal) }
    });
}

/// Calls `end` with the signal, on a thread of its own, `grace` after the
/// first of `signals` comes.
#[cfg(unix)]
fn ends_after(signals: &[i32], grace: Duration, end: impl FnOnce(i32) + Send + 'static) {
    let Ok(mut caught) = signal_hook::iterator::Signals::new(signals) else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("arko-end".into())
        .spawn(move || {
            if let Some(signal) = caught.forever().next() {
                std::thread::sleep(grace);
                end(signal);
            }
        });
}

/// Logs go to the `arko.log` of the session in `dir`, not the terminal.
/// `RUST_LOG` sets the level (info by default).
pub(crate) fn start_log(dir: &Path) {
    let _ = LOG.set(dir.join(session::LOG_FILE));
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(session::LOG_FILE))
    else {
        return;
    };
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .target(env_logger::Target::Pipe(Box::new(file)))
        .try_init();
}

pub(crate) fn list_sessions(root: &Path) {
    let lines = session_lines(root);
    if lines.is_empty() {
        println!("No sessions yet ({}).", root.join("sessions").display());
        return;
    }
    for line in lines {
        println!("{line}");
    }
}

/// The sessions in Arko's folder `root`, a line each, with its ID, model, and
/// folder, and its name (the one the user gave it, a model's, or its first
/// words, as everything else shows it).
fn session_lines(root: &Path) -> Vec<String> {
    session::list(root)
        .into_iter()
        .map(|(session, settings)| {
            let conversations =
                crate::conversations::Conversations::load(&session.dir).unwrap_or_default();
            format!(
                "{}  {}  {}  \"{}\"",
                session.id,
                settings.main.model,
                settings.workspace.display(),
                crate::sessions::title(&session, &conversations, &settings)
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{Effort, ModelSettings, resolve_model};

    /// A signal ends the process after the grace, from a thread of its own,
    /// which a stuck runtime can't hold up.
    #[cfg(unix)]
    #[test]
    fn a_signal_ends_the_process_after_its_grace() {
        let (ended, end) = std::sync::mpsc::channel();
        let grace = Duration::from_millis(200);
        ends_after(&[libc::SIGUSR2], grace, move |signal| {
            let _ = ended.send(signal);
        });
        let sent = std::time::Instant::now();
        // SAFETY: raises a signal the handler above takes.
        assert_eq!(unsafe { libc::raise(libc::SIGUSR2) }, 0);
        assert_eq!(end.recv_timeout(Duration::from_secs(5)), Ok(libc::SIGUSR2));
        assert!(sent.elapsed() >= grace);
    }

    /// The variable that makes [`a_stuck_end_gives_the_terminal_back`] the
    /// process whose end gets stuck.
    #[cfg(target_os = "linux")]
    const STUCK: &str = "ARKO_TEST_STUCK_END";
    /// What that process writes once it is stuck.
    #[cfg(target_os = "linux")]
    const STUCK_NOW: &str = "stuck now";

    /// A process whose usual end gets stuck, because its runtime is frozen,
    /// still gives the terminal back after the grace, with all the
    /// full-screen view did to it undone and its modes as they were, its
    /// background too, whether it was the terminal's default or set over it.
    /// A frame stopped inside an escape sequence, and keeps standard output's
    /// lock.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_stuck_end_gives_the_terminal_back() {
        if std::env::var_os(STUCK).is_some() {
            be_stuck();
        }
        for over_default in [false, true] {
            let (output, code, before, after) = run_stuck(over_default);
            let shown = String::from_utf8_lossy(&output).to_string();
            assert_eq!(code, Some(128 + libc::SIGTERM), "{shown:?}");
            let stuck = shown.find(STUCK_NOW).expect("stuck") + STUCK_NOW.len();
            let rest = &shown[stuck..];
            assert!(rest.starts_with("\x1b[3"), "{rest:?}");
            let reset = &rest[rest.find('\x18').expect("a CAN")..];
            let background = tui::background_back(over_default);
            let undone = tui::UNDONE.into_iter().chain([("background", background)]);
            for (what, sequence) in undone {
                assert!(reset.contains(sequence), "{what}: {reset:?}");
            }
            // (A colour set over the default stays set.)
            assert_eq!(reset.contains("\x1b]111"), !over_default, "{reset:?}");
            let modes = libc::ICANON | libc::ECHO | libc::ISIG;
            assert_eq!(after & modes, before & modes, "the modes");
        }
    }

    /// Takes the terminal as the full-screen view does, and gets stuck
    /// ([`a_stuck_end_gives_the_terminal_back`]). It ends only by a signal.
    #[cfg(target_os = "linux")]
    fn be_stuck() -> ! {
        use std::io::Write;
        term::save();
        let _terminal = tui::take_terminal().unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        end_when_stuck(Duration::from_millis(300));
        // The runtime's one thread takes the usual end's signals first, then
        // gets stuck before anything else can run on it.
        spawn_end_on_signals(&runtime);
        let (frozen, freezing) = std::sync::mpsc::channel();
        runtime.spawn(async move {
            let _ = frozen.send(());
            loop {
                std::thread::park();
            }
        });
        freezing.recv().unwrap();
        let mut out = std::io::stdout().lock();
        let _ = write!(out, "{STUCK_NOW}\x1b[3");
        let _ = out.flush();
        loop {
            std::thread::park();
        }
    }

    /// A child process, killed when dropped, so a test that fails leaves it
    /// running no longer.
    #[cfg(unix)]
    struct Killed(std::process::Child);

    #[cfg(unix)]
    impl Drop for Killed {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// The variable that makes [`sigterm_ends_running_terminal_jobs`] the
    /// child process holding a live terminal job when SIGTERM arrives.
    #[cfg(unix)]
    const SIGTERM_JOB_MODE: &str = "ARKO_TEST_SIGTERM_JOB_MODE";
    /// Directory shared between parent and child for
    /// [`sigterm_ends_running_terminal_jobs`].
    #[cfg(unix)]
    const SIGTERM_JOB_DIR: &str = "ARKO_TEST_SIGTERM_JOB_DIR";

    /// Ensures a test-spawned descendant PID is killed if an assertion fails.
    #[cfg(unix)]
    struct KilledPid(i32);

    #[cfg(unix)]
    impl Drop for KilledPid {
        fn drop(&mut self) {
            if self.0 > 0 {
                // SAFETY: terminates the test's own spawned descendant process.
                unsafe {
                    libc::kill(self.0, libc::SIGKILL);
                }
            }
        }
    }

    /// SIGTERM ends running `TerminalManager` jobs and their descendants
    /// (which start in their own `setsid` session), both on the usual signal
    /// path (`end_on_signals`) and when the runtime is stuck
    /// (`end_when_stuck`).
    #[cfg(unix)]
    #[test]
    fn sigterm_ends_running_terminal_jobs() {
        if let Ok(mode) = std::env::var(SIGTERM_JOB_MODE) {
            run_sigterm_job_child(&mode);
        }
        for mode in ["normal", "stuck"] {
            let temp = tempfile::tempdir().unwrap();
            let pid_file = temp.path().join("sleep.pid");
            let ready_file = temp.path().join("ready");
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "cli::tests::sigterm_ends_running_terminal_jobs",
                    "--nocapture",
                    "--test-threads",
                    "1",
                ])
                .env(SIGTERM_JOB_MODE, mode)
                .env(SIGTERM_JOB_DIR, temp.path())
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            let mut child = Killed(command.spawn().unwrap());
            let ready_deadline = std::time::Instant::now() + Duration::from_secs(15);
            while !ready_file.exists() {
                if let Some(status) = child.0.try_wait().unwrap() {
                    let mut out = String::new();
                    let mut err = String::new();
                    if let Some(mut stdout) = child.0.stdout.take() {
                        let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
                    }
                    if let Some(mut stderr) = child.0.stderr.take() {
                        let _ = std::io::Read::read_to_string(&mut stderr, &mut err);
                    }
                    panic!(
                        "mode={mode}: child exited before ready ({status:?})\nstdout:\n{out}\nstderr:\n{err}"
                    );
                }
                assert!(
                    std::time::Instant::now() < ready_deadline,
                    "mode={mode}: timed out waiting for child ready file"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
            let sleep_pid: i32 = std::fs::read_to_string(&pid_file)
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            let _kill_sleep = KilledPid(sleep_pid);
            // SAFETY: signal 0 probes whether the `sleep` descendant is alive.
            assert_eq!(
                unsafe { libc::kill(sleep_pid, 0) },
                0,
                "mode={mode}: sleep {sleep_pid} wasn't running before SIGTERM"
            );
            // SAFETY: sends SIGTERM to the child process this test spawned.
            assert_eq!(unsafe { libc::kill(child.0.id() as i32, libc::SIGTERM) }, 0);
            let exit_deadline = std::time::Instant::now() + Duration::from_secs(10);
            let status = loop {
                if let Some(status) = child.0.try_wait().unwrap() {
                    break status;
                }
                assert!(
                    std::time::Instant::now() < exit_deadline,
                    "mode={mode}: child didn't exit after SIGTERM"
                );
                std::thread::sleep(Duration::from_millis(20));
            };
            assert_eq!(
                status.code(),
                Some(128 + libc::SIGTERM),
                "mode={mode}: unexpected exit status {status:?}"
            );
            let reap_deadline = std::time::Instant::now() + Duration::from_secs(5);
            let gone = loop {
                // SAFETY: signal 0 checks whether the descendant still exists.
                let rc = unsafe { libc::kill(sleep_pid, 0) };
                if rc == -1 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                    break true;
                }
                if std::time::Instant::now() >= reap_deadline {
                    break false;
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            assert!(
                gone,
                "mode={mode}: sleep descendant {sleep_pid} survived SIGTERM"
            );
        }
    }

    /// Child process for [`sigterm_ends_running_terminal_jobs`]. Starts a
    /// `TerminalManager` job running `sleep 60`, optionally freezes the Tokio
    /// worker thread, then waits for SIGTERM.
    #[cfg(unix)]
    fn run_sigterm_job_child(mode: &str) -> ! {
        let dir = PathBuf::from(std::env::var_os(SIGTERM_JOB_DIR).unwrap());
        let pid_file = dir.join("sleep.pid");
        let ready_file = dir.join("ready");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        if mode == "stuck" {
            end_when_stuck(Duration::from_millis(200));
        }
        spawn_end_on_signals(&runtime);
        let config = arko_agents::terminal::TerminalConfig::new(dir.join("jobs"))
            .with_memory_max_bytes(crate::command_memory::limit().unwrap());
        let manager = arko_agents::terminal::TerminalManager::new(config).unwrap();
        let owner = uuid::Uuid::new_v4();
        let context = arko_agents::TaskContext::new(owner, "main", "test", &dir);
        let command = "sleep 60 & child=$!; printf '%s\\n' \"$child\" > sleep.pid.tmp && mv sleep.pid.tmp sleep.pid; wait \"$child\"";
        let _entered = runtime.enter();
        let _started = manager
            .start(
                &context,
                command,
                arko_agents::terminal::StartOptions {
                    terminal: false,
                    detect_prompts: false,
                    timeout: Some(Duration::from_secs(60)),
                    held: false,
                    shell_args: None,
                    label: None,
                },
            )
            .unwrap();
        drop(_entered);
        let wait_pid = std::time::Instant::now() + Duration::from_secs(10);
        while !pid_file.exists() {
            assert!(
                std::time::Instant::now() < wait_pid,
                "sleep.pid was not written"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        if mode == "stuck" {
            let (frozen, freezing) = std::sync::mpsc::channel();
            runtime.spawn(async move {
                let _ = frozen.send(());
                loop {
                    std::thread::park();
                }
            });
            freezing.recv().unwrap();
        }
        let ready_tmp = dir.join("ready.tmp");
        std::fs::write(&ready_tmp, b"ready\n").unwrap();
        std::fs::rename(&ready_tmp, &ready_file).unwrap();
        let _keep = (runtime, manager);
        loop {
            std::thread::park();
        }
    }

    /// Runs [`be_stuck`] in a terminal of its own, answers its questions
    /// ([`tui::terminal_answer`], its background set over the default with
    /// `over_default`), and sends it SIGTERM once it is stuck. Returns what
    /// it wrote, its exit code, and the terminal's local modes before and
    /// after.
    #[cfg(target_os = "linux")]
    fn run_stuck(over_default: bool) -> (Vec<u8>, Option<i32>, libc::tcflag_t, libc::tcflag_t) {
        use std::io::{Read, Write};
        use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
        use std::os::unix::process::CommandExt;
        let (mut master, slave) = {
            let (mut master, mut slave) = (0, 0);
            let size = libc::winsize {
                ws_row: 24,
                ws_col: 80,
                ws_xpixel: 0,
                ws_ypixel: 0,
            };
            // SAFETY: two descriptors and a size for a new terminal.
            let made = unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    &size,
                )
            };
            assert_eq!(made, 0);
            // SAFETY: the descriptors `openpty` just opened, owned here.
            unsafe {
                (
                    std::fs::File::from(OwnedFd::from_raw_fd(master)),
                    OwnedFd::from_raw_fd(slave),
                )
            }
        };
        let modes = || {
            // SAFETY: `termios` is plain data that `tcgetattr` fills in.
            let mut mode: libc::termios = unsafe { std::mem::zeroed() };
            assert_eq!(unsafe { libc::tcgetattr(slave.as_raw_fd(), &mut mode) }, 0);
            mode.c_lflag
        };
        let before = modes();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "cli::tests::a_stuck_end_gives_the_terminal_back",
                "--nocapture",
                "--test-threads",
                "1",
            ])
            // (What the terminal is taken to support comes from its answers
            // alone, as an unknown xterm's.)
            .env_clear()
            .env("TERM", "xterm-256color")
            .env(STUCK, "1")
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave.try_clone().unwrap());
        // SAFETY: only calls that are safe between fork and exec.
        let mut child = Killed(
            unsafe {
                command.pre_exec(|| {
                    libc::setsid();
                    libc::ioctl(0, libc::TIOCSCTTY, 0);
                    Ok(())
                })
            }
            .spawn()
            .unwrap(),
        );
        let started = std::time::Instant::now();
        let mut output = Vec::new();
        let (mut answered, mut signalled, mut ended) = (0, false, false);
        let mut quiet_since = std::time::Instant::now();
        loop {
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "{:?}",
                String::from_utf8_lossy(&output)
            );
            let mut poll = libc::pollfd {
                fd: master.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one descriptor to wait on.
            if unsafe { libc::poll(&mut poll, 1, 50) } > 0 {
                let mut chunk = [0; 4096];
                match master.read(&mut chunk) {
                    Ok(count) if count > 0 => {
                        output.extend_from_slice(&chunk[..count]);
                        quiet_since = std::time::Instant::now();
                    }
                    _ => {}
                }
            }
            let shown = String::from_utf8_lossy(&output);
            // (Each question ends with the device's attributes.)
            while answered < shown.matches("\x1b[c").count() {
                let answer = tui::terminal_answer(answered, over_default);
                master.write_all(answer.as_bytes()).unwrap();
                answered += 1;
            }
            if !signalled && shown.contains(STUCK_NOW) {
                // SAFETY: a signal to the child this test started.
                unsafe { libc::kill(child.0.id() as i32, libc::SIGTERM) };
                signalled = true;
            }
            ended = ended || child.0.try_wait().is_ok_and(|status| status.is_some());
            if ended && quiet_since.elapsed() > Duration::from_millis(300) {
                break;
            }
        }
        let code = child.0.wait().unwrap().code();
        (output, code, before, modes())
    }

    /// The listing names each session as the sidebar of an app does, the
    /// short name from its first words, a model's, or the user's.
    #[test]
    fn the_listing_shows_each_sessions_name() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        let luna = ModelSettings {
            model: resolve_model("luna").unwrap().id,
            effort: Effort::High,
            fast: false,
            cache_1h: false,
            handover_at: None,
        };
        assert!(session_lines(&root).is_empty());
        let session = session::Session::create(&root).unwrap();
        let first = "Fix the flaky scroll test in the sidebar before the release";
        session
            .save_settings(&session::Settings {
                title: Some(crate::ui::cut(first, 80)),
                ..session::Settings::for_test(temp.path(), &luna)
            })
            .unwrap();
        let line = || session_lines(&root).remove(0);
        let expect = |name: &str| {
            assert!(
                line().ends_with(&format!("  \"{name}\"")),
                "{name}: {}",
                line()
            );
        };
        assert!(line().starts_with(&format!("{}  gpt-6-luna  ", session.id)));
        expect("Fix the flaky scroll test in…");
        session.set_generated_name("Flaky scroll test").unwrap();
        expect("Flaky scroll test");
        session.rename("Pears").unwrap();
        expect("Pears");
    }

    #[test]
    fn help_lists_the_accepted_values_and_links_to_the_reference() {
        let mut command = <Args as clap::CommandFactory>::command();
        for help in [command.render_help(), command.render_long_help()] {
            let text = help.to_string();
            assert!(text.contains("docs/cli.md"));
            for arg in command.get_arguments() {
                for value in arg.get_possible_values() {
                    let name = value.get_name();
                    assert!(text.contains(name), "{} is missing {name}", arg.get_id());
                }
            }
        }
    }

    #[test]
    fn version_flag_prints_the_build_id() {
        let error = Args::try_parse_from(["arko", "--version"]).unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::DisplayVersion);
        assert_eq!(
            error.to_string().trim(),
            format!("arko {}", crate::build_info::ID)
        );
    }
}
