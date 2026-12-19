//! Arko uses API keys for Anthropic, OpenAI, Google Gemini, OpenRouter, and
//! Voyage search indexes. It also supports a ChatGPT login through a Codex
//! `auth.json`. Setup prompts for missing credentials or a problem with the
//! chosen model's login file. It also checks Claude Code's own login.
//!
//! Arko looks for API keys in the system keyring ([`crate::keyring`]), then
//! in the environment. It never reads them from files ([`in_use`]). Keys
//! entered during setup, through `/keys`, or in an app's accounts screen
//! take effect immediately. Arko saves them in the keyring. If the keyring
//! is unavailable, nothing is saved. Set the key in the environment
//! instead.
//!
//! Other settings can come from the environment or `.env` files. Examples
//! include the long prompt cache (`ARKO_CACHE_1H`), OpenAI authentication
//! (`ARKO_OPENAI_AUTH`), and the Windows shell (`ARKO_SHELL`). Arko doesn't
//! export settings it reads here to the environment of commands that agents
//! run.

#[cfg(feature = "tui")]
use std::borrow::Cow;
use std::collections::HashMap;
#[cfg(feature = "tui")]
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[cfg(feature = "tui")]
use rustyline::completion::{Completer, FilenameCompleter, Pair};
#[cfg(feature = "tui")]
use rustyline::config::Configurer;
#[cfg(feature = "tui")]
use rustyline::error::ReadlineError;
#[cfg(feature = "tui")]
use rustyline::highlight::{CmdKind, Highlighter};
#[cfg(feature = "tui")]
use rustyline::hint::Hinter;
#[cfg(feature = "tui")]
use rustyline::validate::Validator;
#[cfg(feature = "tui")]
use rustyline::{ColorMode, Context, Helper};

use crate::session;
#[cfg(feature = "tui")]
use crate::ui::Output;
use crate::{antigravity, claude_code};

/// The Anthropic API key.
pub const ANTHROPIC_KEY: &str = "ANTHROPIC_API_KEY";
/// The OpenAI API key for calls billed per token.
pub const OPENAI_KEY: &str = "OPENAI_API_KEY";
/// The Google Gemini API key, as Google names it now.
pub const GEMINI_KEY: &str = "GEMINI_API_KEY";
/// The Google Gemini API key's older name, which comes first.
pub const GOOGLE_KEY: &str = "GOOGLE_API_KEY";
/// The OpenRouter API key.
pub const OPENROUTER_KEY: &str = "OPENROUTER_API_KEY";
/// The Codex auth.json that holds the ChatGPT login.
pub const CODEX_AUTH: &str = "ARKO_CODEX_AUTH";
/// How new sessions reach OpenAI models, either `chatgpt` or `api-key`.
pub const OPENAI_AUTH: &str = "ARKO_OPENAI_AUTH";
/// The long prompt cache for new sessions (Claude's hour, OpenAI's 12
/// hours on an API key), `1` or `0`.
pub const CACHE_1H: &str = "ARKO_CACHE_1H";
/// Whether new sessions have Arko's built-in skills, either `1` or `0`.
pub const BUILTIN_SKILLS: &str = "ARKO_BUILTIN_SKILLS";
/// The built-in skills new sessions leave out, by name, separated by commas.
pub const BUILTIN_SKILLS_OFF: &str = "ARKO_BUILTIN_SKILLS_OFF";
/// The tools new sessions' agents are offered, `classic` or `both`.
pub const TOOLS: &str = "ARKO_TOOLS";
/// The shell new sessions run commands in on Windows, either `cmd` or `powershell`.
pub const SHELL: &str = "ARKO_SHELL";
/// Whether new sessions' workers may run on models billed per token, either
/// `plans`, `ask`, or `api`.
pub const WORKER_BILLING: &str = "ARKO_WORKER_BILLING";
/// New sessions' daily API budget in dollars, or `off`.
pub const API_BUDGET: &str = "ARKO_API_BUDGET";
/// The Voyage API key, for the search indexes' embeddings.
pub const VOYAGE_KEY: &str = "VOYAGE_API_KEY";
/// The full-screen view's theme, by name.
pub const THEME: &str = "ARKO_THEME";
/// The API keys, which come from the keyring or the environment and never
/// from a file ([`in_use`]). Arko saves all but GOOGLE_API_KEY in the
/// keyring, a Gemini key's older name, which it reads from the environment
/// only.
pub(crate) const SECRETS: [&str; 6] = [
    ANTHROPIC_KEY,
    OPENAI_KEY,
    GEMINI_KEY,
    GOOGLE_KEY,
    OPENROUTER_KEY,
    VOYAGE_KEY,
];
/// The settings a `.env` file can hold. It may set others, which are left
/// alone, API keys among them.
const DOTENV_KEYS: [&str; 14] = [
    CODEX_AUTH,
    OPENAI_AUTH,
    CACHE_1H,
    BUILTIN_SKILLS,
    BUILTIN_SKILLS_OFF,
    TOOLS,
    SHELL,
    WORKER_BILLING,
    API_BUDGET,
    crate::glyphs::SYMBOLS,
    THEME,
    crate::remote::HOST_VARIABLE,
    crate::index::LIMITS_SETTING,
    crate::command_memory::SETTING,
];

/// The Arko folders ([`crate::keyring::identity`]) whose ChatGPT logins
/// were chosen in this run (on the setup screen, with `/chatgpt` or in an
/// app's accounts). For their sessions, the logins kept in the folder
/// ([`LOGINS_FILE`], read each time) come before every other source.
static CHOSEN: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// The file in Arko's folder that keeps the ChatGPT logins chosen there,
/// for later runs.
pub const LOGINS_FILE: &str = "chatgpt-logins.json";

/// Where a setting comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Environment,
    DotEnv(PathBuf),
    /// The keyring, where Arko saved it (an API key).
    Keyring,
}

/// A setting, if it is set, as the session's [`Env`] finds it.
pub fn var(name: &str) -> Option<String> {
    lookup(name).map(|(value, _)| value)
}

fn lookup(name: &str) -> Option<(String, Source)> {
    current().lookup(name)
}

/// Sources of settings and credentials for a session. API keys
/// ([`SECRETS`]) come from the keyring or, as a fallback, the process
/// environment ([`in_use`]). Arko stores ChatGPT logins separately
/// ([`chatgpt_logins`]).
///
/// For other settings, the first source that defines a value takes
/// precedence:
///
/// 1. The process environment
/// 2. The nearest `.env` in the session folder or a parent
/// 3. The `.env` beside the Arko executable
/// 4. The `.env` in Arko's folder
///
/// Arko reads these files once when it creates `Env` and never writes to
/// them. It reads the keyring at session startup
/// ([`crate::keyring::load`]).
#[derive(Clone, Default)]
pub struct Env {
    /// The settings in the files, each with the first file that sets it.
    files: Arc<HashMap<&'static str, (String, PathBuf)>>,
    /// The `.env` in Arko's folder. `None` when Arko's folder isn't known.
    arko: Option<PathBuf>,
    /// The folder of Codex's own login in place of Codex's default (tests).
    codex_home: Option<PathBuf>,
}

/// The files and the settings each sets, without their values.
impl std::fmt::Debug for Env {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut names: Vec<(&str, &Path)> = self
            .files
            .iter()
            .map(|(name, (_, path))| (*name, path.as_path()))
            .collect();
        names.sort();
        f.debug_struct("Env")
            .field("files", &names)
            .field("arko", &self.arko)
            .field("codex_home", &self.codex_home)
            .finish()
    }
}

impl Env {
    /// The `.env` files for `folder` (a session's workspace, else the
    /// current directory's), with the one beside Arko's program when
    /// `beside_binary`, and the one in Arko's folder (ARKO_HOME, else the
    /// user's data folder).
    pub fn for_folder(folder: Option<&Path>, beside_binary: bool) -> Env {
        let root = session::data_root().ok();
        Env::for_folder_in(folder, beside_binary, root.as_deref())
    }

    /// As [`for_folder`](Self::for_folder), with Arko's folder `root` (an
    /// app's, or [`Options::root`](crate::Options::root)). Its `.env` is
    /// read last, and its keys are those saved in the keyring for it.
    pub fn for_folder_in(folder: Option<&Path>, beside_binary: bool, root: Option<&Path>) -> Env {
        let program = beside_binary
            .then(|| std::env::current_exe().ok())
            .flatten();
        Env::for_program(folder, program.as_deref(), root)
    }

    /// As [`for_folder_in`](Self::for_folder_in), with the `.env` beside
    /// `program` (Arko's program, when it is read).
    fn for_program(folder: Option<&Path>, program: Option<&Path>, root: Option<&Path>) -> Env {
        let beside = program.and_then(|program| program.parent().map(|folder| folder.join(".env")));
        let arko = root.map(|root| root.join(".env"));
        Env::read(&dotenv_paths(folder, beside, arko.clone()), arko)
    }

    /// The settings in the files at `paths`, in order. The first that sets
    /// one is read. `arko` is Arko's own `.env`.
    fn read(paths: &[PathBuf], arko: Option<PathBuf>) -> Env {
        let mut values = HashMap::new();
        for path in paths {
            for (key, value) in read_dotenv(path) {
                values.entry(key).or_insert((value, path.clone()));
            }
        }
        Env {
            files: Arc::new(values),
            arko,
            codex_home: None,
        }
    }

    /// The `.env` in Arko's folder, which Arko reads last.
    pub fn arko_dotenv(&self) -> Result<PathBuf, String> {
        self.arko
            .clone()
            .ok_or_else(|| "Arko's folder isn't known. Set ARKO_HOME".to_string())
    }

    /// Arko's folder, whose keys are saved in the keyring, when it is known.
    fn root(&self) -> Option<&Path> {
        self.arko.as_deref().and_then(Path::parent)
    }

    /// The key `name` Arko saved in the keyring for its folder.
    fn saved(&self, name: &str) -> Option<String> {
        crate::keyring::value(self.root()?, name)
    }

    /// A setting's value, if one of the places this looks in sets it.
    pub fn var(&self, name: &str) -> Option<String> {
        self.lookup(name).map(|(value, _)| value)
    }

    /// These settings with Codex's own login in `home` (its `auth.json`),
    /// so a test doesn't see the login of the computer it runs on.
    #[cfg(test)]
    pub(crate) fn with_codex_home(mut self, home: &Path) -> Self {
        self.codex_home = Some(home.to_path_buf());
        self
    }

    /// A setting and where it comes from. A key is as [`in_use`] finds it,
    /// and GOOGLE_API_KEY only as the environment sets it.
    pub fn lookup(&self, name: &str) -> Option<(String, Source)> {
        if let Some(key) = KEYS.into_iter().find(|key| key.name == name) {
            return in_use_with(key, &environment, &|name| self.saved(name)).map(|in_use| {
                let source = match in_use.source {
                    KeySource::Keyring => Source::Keyring,
                    KeySource::Environment => Source::Environment,
                };
                (in_use.value, source)
            });
        }
        if let Some(value) = environment(name) {
            return Some((value, Source::Environment));
        }
        if SECRETS.contains(&name) {
            return None;
        }
        self.file_entry(name)
            .map(|(value, path)| (value, Source::DotEnv(path)))
    }

    /// The `.env` setting `name` with the file it came from.
    fn file_entry(&self, name: &str) -> Option<(String, PathBuf)> {
        let (value, path) = self.files.get(name)?;
        Some((value.clone(), path.clone()))
    }
}

/// The `.env` files a session in `folder` reads, in order, meaning the nearest in
/// `folder` or a parent, `beside` (the program's), then `arko` (Arko's
/// folder's), each once.
fn dotenv_paths(
    folder: Option<&Path>,
    beside: Option<PathBuf>,
    arko: Option<PathBuf>,
) -> Vec<PathBuf> {
    let nearest = folder.and_then(|folder| {
        folder
            .ancestors()
            .map(|folder| folder.join(".env"))
            .find(|path| path.is_file())
    });
    let mut paths: Vec<PathBuf> = Vec::new();
    for path in nearest.into_iter().chain(beside).chain(arko) {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

/// The `Env` the process reads, until a session sets its own. It is the current
/// directory's.
static CURRENT: Mutex<Option<Env>> = Mutex::new(None);

/// The `Env` settings and keys are read from now, meaning the session's (each
/// session's own, where several run in one process).
pub fn current() -> Env {
    if let Some(env) = crate::context::env() {
        return env;
    }
    CURRENT
        .lock()
        .unwrap()
        .get_or_insert_with(first_env)
        .clone()
}

/// The process's `Env` until a session sets one. It is the current directory's.
/// Tests read no file, so the settings of the computer they run on (its
/// Arko folder's `.env`) don't change what they see, whichever test sets
/// one first.
fn first_env() -> Env {
    if cfg!(test) {
        return Env::default();
    }
    Env::for_folder(std::env::current_dir().ok().as_deref(), true)
}

/// Reads settings and keys from `env` from now on, such as the session's
/// once it is known.
pub fn use_env(env: Env) {
    if !crate::context::set_env(&env) {
        *CURRENT.lock().unwrap() = Some(env);
    }
}

/// An API key added or removed in this process, which the other sessions
/// open on the same Arko folder use too ([`changes`]).
#[derive(Clone)]
pub struct KeyChange {
    /// Arko's folder, whose sessions it is for, as
    /// [`crate::keyring::identity`] writes it.
    pub root: PathBuf,
    pub key: &'static Key,
    /// The key added. `None` means removed, and each session goes by the next
    /// one it reads, if any.
    pub value: Option<String>,
    /// Who changed it (one session's keys), which has it already.
    pub origin: u64,
}

impl std::fmt::Debug for KeyChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyChange")
            .field("root", &self.root)
            .field("key", &self.key.name)
            .field("added", &self.value.is_some())
            .field("origin", &self.origin)
            .finish()
    }
}

fn change_sender() -> &'static tokio::sync::broadcast::Sender<KeyChange> {
    static SENDER: std::sync::OnceLock<tokio::sync::broadcast::Sender<KeyChange>> =
        std::sync::OnceLock::new();
    SENDER.get_or_init(|| tokio::sync::broadcast::channel(64).0)
}

/// The keys added and removed in this process from now on.
pub fn changes() -> tokio::sync::broadcast::Receiver<KeyChange> {
    change_sender().subscribe()
}

/// Tells the open sessions that a key was added or removed.
pub fn announce(change: KeyChange) {
    let _ = change_sender().send(change);
}

/// The settings Arko reads in the `.env` file at `path`. A relative
/// ARKO_CODEX_AUTH is relative to the file's folder.
fn read_dotenv(path: &Path) -> Vec<(&'static str, String)> {
    // (API keys aren't among the settings it can hold.)
    let Ok(entries) = dotenvy::from_path_iter(path) else {
        return Vec::new();
    };
    let mut found: Vec<(&'static str, String)> = Vec::new();
    for (key, value) in entries.filter_map(Result::ok) {
        let Some(&key) = DOTENV_KEYS.iter().find(|known| **known == key) else {
            continue;
        };
        if value.trim().is_empty() || found.iter().any(|(seen, _)| *seen == key) {
            continue;
        }
        let value = if key == CODEX_AUTH {
            let folder = path.parent().unwrap_or(Path::new(""));
            let paths = login_paths(&value, Some(folder));
            join_logins(&paths).unwrap_or(value)
        } else {
            value
        };
        found.push((key, value));
    }
    found
}

/// `~` and `~/...` with the home directory in place of `~`.
pub(crate) fn expand_home(path: &str) -> PathBuf {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|home| !home.is_empty())
        .map(PathBuf::from);
    match home {
        Some(home) if path == "~" => home,
        Some(home) => match path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
            Some(rest) => home.join(rest),
            None => PathBuf::from(path),
        },
        None => PathBuf::from(path),
    }
}

/// The Codex auth.json files in ARKO_CODEX_AUTH's `value`, in order. It is
/// one path, or several separated as the PATH variable's are (`:`, and `;`
/// on Windows). A value that names a file as a whole is one path. A
/// relative path is relative to `folder`, if there is one.
fn login_paths(value: &str, folder: Option<&Path>) -> Vec<PathBuf> {
    let resolve = |path: &str| match folder {
        Some(folder) => folder.join(expand_home(path.trim())),
        None => expand_home(path.trim()),
    };
    let whole = resolve(value);
    if whole.is_file() {
        return vec![whole];
    }
    std::env::split_paths(value)
        .filter(|path| !path.as_os_str().is_empty())
        .map(|path| resolve(&path.to_string_lossy()))
        .collect()
}

/// `paths` as ARKO_CODEX_AUTH holds them, with one path as it is, several as
/// [`login_paths`] reads them.
/// Fails, naming the path, when one of several holds the separator.
fn join_logins(paths: &[PathBuf]) -> Result<String, String> {
    if let [one] = paths {
        return Ok(one.to_string_lossy().into_owned());
    }
    std::env::join_paths(paths)
        .map(|joined| joined.to_string_lossy().into_owned())
        .map_err(|_| {
            let separator = if cfg!(windows) { ';' } else { ':' };
            let path = paths
                .iter()
                .find(|path| std::env::join_paths([path]).is_err());
            format!(
                "{} can't be in a list of logins, because its path holds `{separator}`.",
                path.map_or_else(String::new, |path| path.display().to_string())
            )
        })
}

/// A yes-or-no setting, either `1`, `true`, `yes`, or `on`, or `0`, `false`, `no`,
/// or `off`. `None` when it isn't set. Another value is an error.
pub fn switch(name: &str) -> Result<Option<bool>, String> {
    let Some((value, source)) = lookup(name) else {
        return Ok(None);
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(Some(true)),
        "0" | "false" | "no" | "off" => Ok(Some(false)),
        _ => Err(format!(
            "{name} ({}) is `{value}`. Set it to 1 or 0",
            describe(&source)
        )),
    }
}

/// The Codex auth.json files to use, in order of preference, as
/// [`chatgpt_logins`] finds them. None leaves it to Codex's default
/// (`$CODEX_HOME/auth.json`, else `~/.codex/auth.json`).
pub fn codex_auths(flag: Option<&Path>) -> Vec<PathBuf> {
    match chosen_logins(flag) {
        Some((paths, _)) => paths,
        None => Vec::new(),
    }
}

/// Returns the selected ChatGPT logins and their source. Checks the current
/// run's selection, `flag` (`--codex-auth`), `ARKO_CODEX_AUTH` (one or more
/// paths per [`login_paths`]), and Arko's saved [`LOGINS_FILE`] in that
/// order. Returns `None` if none specify logins.
fn chosen_logins(flag: Option<&Path>) -> Option<(Vec<PathBuf>, LoginSource)> {
    let env = current();
    let root = env.root().map(crate::keyring::identity);
    if let Some(paths) = root
        .as_deref()
        .filter(|root| CHOSEN.lock().unwrap().iter().any(|chosen| chosen == root))
        .and_then(saved_logins)
    {
        return Some((paths, LoginSource::Entered));
    }
    if let Some(flag) = flag {
        return Some((vec![flag.to_path_buf()], LoginSource::Flag));
    }
    if let Some(value) = var(CODEX_AUTH) {
        return Some((login_paths(&value, None), LoginSource::Setting));
    }
    root.as_deref()
        .and_then(saved_logins)
        .map(|paths| (paths, LoginSource::Entered))
}

/// The ChatGPT logins saved in Arko's folder `root`, when there are some.
fn saved_logins(root: &Path) -> Option<Vec<PathBuf>> {
    #[derive(serde::Deserialize)]
    struct Saved {
        logins: Vec<PathBuf>,
    }
    let text = std::fs::read_to_string(root.join(LOGINS_FILE)).ok()?;
    let saved: Saved = serde_json::from_str(&text).ok()?;
    (!saved.logins.is_empty()).then_some(saved.logins)
}

/// Codex's own auth.json, the one `codex login` writes
/// (`$CODEX_HOME/auth.json`, else `~/.codex/auth.json`). `None` when the
/// home folder isn't known.
pub fn codex_own_login() -> Option<PathBuf> {
    use arko_ai::CodexAuthFile;
    match current().codex_home {
        Some(home) => Some(home.join("auth.json")),
        None => CodexAuthFile::default_path(),
    }
}

/// The first of [`codex_auths`].
pub fn codex_auth(flag: Option<&Path>) -> Option<PathBuf> {
    codex_auths(flag).into_iter().next()
}

/// Whether the Codex auth.json at `path` holds a ChatGPT login, else why
/// not.
fn check_login(path: &Path) -> Result<(), String> {
    arko_ai::CodexAuthFile::load(path)
        .map_err(|error| error.to_string())
        .and_then(|auth| {
            auth.credentials()
                .map(|_| ())
                .map_err(|error| format!("it holds no ChatGPT login ({error})"))
        })
}

/// Where the ChatGPT login is read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginSource {
    /// Chosen in Arko (the setup screen, `/chatgpt`, an app's accounts).
    Entered,
    /// `--codex-auth`.
    Flag,
    /// ARKO_CODEX_AUTH, in the environment or a .env file.
    Setting,
    /// Codex's own (`$CODEX_HOME/auth.json`, else `~/.codex/auth.json`).
    Default,
}

/// Whether the ChatGPT login can be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoginState {
    Ready,
    /// There is no file there.
    Missing,
    /// The file is there but holds no login Arko can use, and the text says
    /// why.
    Invalid(String),
}

/// The ChatGPT login, with its Codex auth.json, where Arko takes it from,
/// and whether it works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatGptLogin {
    /// `None` when no file is set and Codex's own folder isn't known.
    pub path: Option<PathBuf>,
    pub source: LoginSource,
    pub state: LoginState,
}

/// The first of [`chatgpt_logins`], the ChatGPT login Arko uses first.
pub fn chatgpt_login(flag: Option<&Path>) -> ChatGptLogin {
    chatgpt_logins(flag)
        .into_iter()
        .next()
        .unwrap_or(ChatGptLogin {
            path: None,
            source: LoginSource::Default,
            state: LoginState::Missing,
        })
}

/// The ChatGPT logins Arko uses, in order of preference. They are those
/// chosen in this run, else `flag` (`--codex-auth`), else ARKO_CODEX_AUTH,
/// else those saved in Arko's folder, else Codex's own (which is none when
/// Codex's folder isn't known).
pub fn chatgpt_logins(flag: Option<&Path>) -> Vec<ChatGptLogin> {
    let (paths, source) = chosen_logins(flag).unwrap_or_else(|| {
        (
            codex_own_login().into_iter().collect(),
            LoginSource::Default,
        )
    });
    paths
        .into_iter()
        .map(|path| {
            let state = if path.is_file() {
                match check_login(&path) {
                    Ok(()) => LoginState::Ready,
                    Err(why) => LoginState::Invalid(why),
                }
            } else {
                LoginState::Missing
            };
            ChatGptLogin {
                path: Some(path),
                source,
                state,
            }
        })
        .collect()
}

/// Uses the Codex auth.json at `path` as the ChatGPT login from now on,
/// for the sessions of Arko's folder `root`, in this process and (saved in
/// [`LOGINS_FILE`] there) in later ones. Replies the login when the file
/// holds one, else why not.
pub fn set_chatgpt_login(root: &Path, path: &Path) -> Result<ChatGptLogin, String> {
    let env = Env::for_folder_in(None, true, Some(root));
    let path = checked_login(path)?;
    with_logins_file(root, || save_logins(root, &[path]))?;
    announce_logins(root);
    Ok(crate::context::with_env(env, || chatgpt_login(None)))
}

/// The absolute path of the Codex auth.json at `path`, when it holds a
/// ChatGPT login, else why not.
fn checked_login(path: &Path) -> Result<PathBuf, String> {
    let path = std::path::absolute(path).map_err(|error| error.to_string())?;
    check_login(&path).map_err(|why| format!("Could not use {} ({why}).", path.display()))?;
    Ok(path)
}

/// Saves `paths` as the ChatGPT logins of Arko's folder `root`, in this
/// process and (in [`LOGINS_FILE`] there) in later ones. No paths take the
/// choice back, so Codex's own login is used, unless ARKO_CODEX_AUTH names
/// some. (With the file's lock held, see [`with_logins_file`].)
fn save_logins(root: &Path, paths: &[PathBuf]) -> Result<(), String> {
    let file = root.join(LOGINS_FILE);
    let written = if paths.is_empty() {
        match std::fs::remove_file(&file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    } else {
        let text = serde_json::to_string_pretty(&serde_json::json!({ "logins": paths }))
            .map_err(|error| error.to_string())?;
        write_private(&file, &(text + "\n"))
    };
    written.map_err(|error| format!("could not save {} ({error})", file.display()))?;
    let root = crate::keyring::identity(root);
    let mut chosen = CHOSEN.lock().unwrap();
    chosen.retain(|folder| *folder != root);
    if !paths.is_empty() {
        chosen.push(root);
    }
    Ok(())
}

/// Runs `work` with the lock on Arko's folder `root`'s [`LOGINS_FILE`]
/// held, so programs that change the logins at once (an app and Arko in a
/// terminal) each read what the other wrote.
fn with_logins_file<T>(root: &Path, work: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    let locked = || -> std::io::Result<std::fs::File> {
        std::fs::create_dir_all(root)?;
        let mut options = std::fs::OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let lock = options.open(root.join(format!("{LOGINS_FILE}.lock")))?;
        lock.lock()?;
        Ok(lock)
    };
    let _lock = locked().map_err(|error| {
        format!(
            "could not change {} ({error})",
            root.join(LOGINS_FILE).display()
        )
    })?;
    work()
}

/// Adds the Codex auth.json at `path` after the ChatGPT logins the
/// sessions of Arko's folder `root` use, and saves the list as
/// [`set_chatgpt_login`] saves one. While none is set, the list is Codex's
/// own login (when its file holds one) and then `path`. Fails when the file
/// holds no ChatGPT login, is in the list already, or holds an account
/// another login already is. Replies the logins now.
pub fn add_chatgpt_login(root: &Path, path: &Path) -> Result<Vec<ChatGptLogin>, String> {
    add_chatgpt_login_in(&Env::for_folder_in(None, true, Some(root)), root, path)
}

/// [`add_chatgpt_login`] with the settings `env`.
fn add_chatgpt_login_in(env: &Env, root: &Path, path: &Path) -> Result<Vec<ChatGptLogin>, String> {
    let logins = with_logins(env, None, |paths, _| add_login_to(paths, path))?;
    announce_logins(root);
    Ok(logins)
}

/// Removes the Codex auth.json at `path` from the ChatGPT logins the
/// sessions of Arko's folder `root` use. The last one removed goes back to
/// Codex's own login, as [`clear_chatgpt_login`] does. Replies the logins
/// now.
pub fn remove_chatgpt_login(root: &Path, path: &Path) -> Result<Vec<ChatGptLogin>, String> {
    remove_chatgpt_login_in(&Env::for_folder_in(None, true, Some(root)), root, path)
}

/// [`remove_chatgpt_login`] with the settings `env`.
fn remove_chatgpt_login_in(
    env: &Env,
    root: &Path,
    path: &Path,
) -> Result<Vec<ChatGptLogin>, String> {
    let logins = with_logins(env, None, |paths, codex_own| {
        remove_login_from(paths, path, codex_own)
    })?;
    announce_logins(root);
    Ok(logins)
}

/// Puts the Codex auth.json at `path` first among the ChatGPT logins the
/// sessions of Arko's folder `root` use, which are tried in order. Replies
/// the logins now.
pub fn first_chatgpt_login(root: &Path, path: &Path) -> Result<Vec<ChatGptLogin>, String> {
    let env = Env::for_folder_in(None, true, Some(root));
    let logins = with_logins(&env, None, |paths, _| first_login_of(paths, path))?;
    announce_logins(root);
    Ok(logins)
}

/// Adds `path` to `paths`, as [`add_chatgpt_login`] says.
pub(crate) fn add_login_to(paths: &mut Vec<PathBuf>, path: &Path) -> Result<(), String> {
    let path = checked_login(path)?;
    if paths.contains(&path) {
        return Err(format!("{} is in the list already.", path.display()));
    }
    let account = login_account(&path);
    if let Some(same) = paths
        .iter()
        .find(|other| account.is_some() && login_account(other) == account)
    {
        return Err(format!(
            "{} is the same ChatGPT account as {}.",
            path.display(),
            same.display()
        ));
    }
    paths.push(path);
    Ok(())
}

/// Removes `path` from `paths`, as [`remove_chatgpt_login`] says.
/// `codex_own` says `paths` is Codex's own login, which no setting holds.
pub(crate) fn remove_login_from(
    paths: &mut Vec<PathBuf>,
    path: &Path,
    codex_own: bool,
) -> Result<(), String> {
    let path = std::path::absolute(path).map_err(|error| error.to_string())?;
    let at = paths
        .iter()
        .position(|login| *login == path)
        .ok_or_else(|| format!("{} isn't in the list.", path.display()))?;
    if codex_own {
        return Err(format!(
            "{} is Codex's own login, which Arko uses while no other is set.",
            path.display()
        ));
    }
    paths.remove(at);
    Ok(())
}

/// Puts `path` first in `paths`, as [`first_chatgpt_login`] says.
pub(crate) fn first_login_of(paths: &mut Vec<PathBuf>, path: &Path) -> Result<(), String> {
    let path = std::path::absolute(path).map_err(|error| error.to_string())?;
    let at = paths
        .iter()
        .position(|login| *login == path)
        .ok_or_else(|| format!("{} isn't in the list.", path.display()))?;
    let login = paths.remove(at);
    paths.insert(0, login);
    Ok(())
}

/// Changes the ChatGPT logins in `env` with `change`, which gets the list
/// in use (Codex's own login while none is set, when its file holds a login,
/// with whether that is so. `flag` is a session's `--codex-auth`). It saves
/// the new list in Arko's folder, under the lock of the file it's saved in,
/// and replies the logins now. The open sessions are told
/// ([`announce_logins`]) by the caller, once it has done what it does of
/// its own.
pub(crate) fn with_logins(
    env: &Env,
    flag: Option<&Path>,
    change: impl FnOnce(&mut Vec<PathBuf>, bool) -> Result<(), String>,
) -> Result<Vec<ChatGptLogin>, String> {
    let root = env
        .root()
        .ok_or_else(|| "Arko's folder isn't known. Set ARKO_HOME".to_string())?;
    with_logins_file(root, || {
        crate::context::with_env(env.clone(), || {
            let logins: Vec<ChatGptLogin> = chatgpt_logins(flag)
                .into_iter()
                .filter(|login| {
                    login.source != LoginSource::Default || login.state == LoginState::Ready
                })
                .collect();
            let codex_own = logins
                .first()
                .is_some_and(|login| login.source == LoginSource::Default);
            let mut paths: Vec<PathBuf> =
                logins.into_iter().filter_map(|login| login.path).collect();
            change(&mut paths, codex_own)?;
            save_logins(root, &paths)?;
            Ok(chatgpt_logins(flag))
        })
    })
}

/// The ChatGPT account the Codex auth.json at `path` holds.
fn login_account(path: &Path) -> Option<String> {
    let file = arko_ai::CodexAuthFile::load(path).ok()?;
    Some(file.credentials().ok()?.account_id)
}

/// Goes back to Codex's own ChatGPT login (the auth.json `codex login`
/// writes) for the sessions of Arko's folder `root`. The logins chosen
/// with [`set_chatgpt_login`] are taken back, in this process and from the
/// folder's [`LOGINS_FILE`]. ARKO_CODEX_AUTH, in the environment or a
/// `.env` Arko reads, still comes first. Replies the login used from now
/// on.
pub fn clear_chatgpt_login(root: &Path) -> Result<ChatGptLogin, String> {
    with_logins_file(root, || save_logins(root, &[]))?;
    announce_logins(root);
    Ok(chatgpt_login_in(root))
}

/// The ChatGPT logins the sessions of Arko's folder `root` use, in order
/// (see [`chatgpt_login_in`]).
pub fn chatgpt_logins_in(root: &Path) -> Vec<ChatGptLogin> {
    crate::context::with_env(Env::for_folder_in(None, true, Some(root)), || {
        chatgpt_logins(None)
    })
}

fn login_sender() -> &'static tokio::sync::broadcast::Sender<PathBuf> {
    static SENDER: std::sync::OnceLock<tokio::sync::broadcast::Sender<PathBuf>> =
        std::sync::OnceLock::new();
    SENDER.get_or_init(|| tokio::sync::broadcast::channel(16).0)
}

/// The Arko folders whose ChatGPT logins changed in this process from now
/// on. The open sessions of a folder use its logins as they are then.
pub fn login_changes() -> tokio::sync::broadcast::Receiver<PathBuf> {
    login_sender().subscribe()
}

/// Tells the open sessions of Arko's folder `root` that its ChatGPT logins
/// changed.
pub(crate) fn announce_logins(root: &Path) {
    announce_logins_from(root, 0);
}

/// Sessions also need the origin so they can skip their own updates. Apps
/// subscribe to the folder alone through `login_changes`.
pub(crate) fn session_logins() -> &'static tokio::sync::broadcast::Sender<(PathBuf, u64)> {
    static CHANGES: std::sync::OnceLock<tokio::sync::broadcast::Sender<(PathBuf, u64)>> =
        std::sync::OnceLock::new();
    CHANGES.get_or_init(|| tokio::sync::broadcast::channel(16).0)
}

pub(crate) fn announce_logins_from(root: &Path, origin: u64) {
    let root = crate::keyring::identity(root);
    let _ = session_logins().send((root.clone(), origin));
    let _ = login_sender().send(root);
}

/// The ChatGPT login the sessions of Arko's folder `root` use, read from
/// the environment, the `.env` files, and Arko's folder as they are now (as
/// [`chatgpt_login`] reads it without a `--codex-auth` file). What this
/// process reads otherwise ([`use_env`]) stays as it is.
pub fn chatgpt_login_in(root: &Path) -> ChatGptLogin {
    crate::context::with_env(Env::for_folder_in(None, true, Some(root)), || {
        chatgpt_login(None)
    })
}

/// Credentials a session can't start without.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Need {
    /// No model was chosen, and there is no credential for any provider.
    Any,
    /// The model needs an Anthropic API key.
    AnthropicKey { model: String },
    /// The model needs a ChatGPT login, and `problem` says what failed.
    ChatGptLogin { model: String, problem: String },
    /// The model needs an OpenAI API key.
    OpenAiKey { model: String },
    /// The model needs a Google Gemini API key.
    GeminiKey { model: String },
    /// The model needs an OpenRouter API key.
    OpenRouterKey { model: String },
    /// The model runs in Claude Code, which isn't installed or signed in.
    ClaudeCode {
        model: String,
        problem: claude_code::Problem,
    },
    /// The model needs the Antigravity CLI signed in.
    Antigravity {
        model: String,
        problem: antigravity::Problem,
    },
}

impl Need {
    /// What is missing, as an error where the setup screen can't be shown.
    pub fn message(&self) -> String {
        let setup = "run `arko --setup` in a terminal to enter it";
        let key = |model: &str, name: &str| {
            format!("{model} needs {name}. Set it in the environment, or {setup}")
        };
        match self {
            Need::Any => format!(
                "there are no credentials. Set ANTHROPIC_API_KEY (Claude models), OPENAI_API_KEY (OpenAI models), GEMINI_API_KEY (Gemini models) or OPENROUTER_API_KEY (any model on OpenRouter) in the environment, sign in to ChatGPT with `codex login`, sign in to Claude Code or Antigravity to use your plan, or {setup}"
            ),
            Need::AnthropicKey { model } => key(model, ANTHROPIC_KEY),
            Need::OpenAiKey { model } => key(model, OPENAI_KEY),
            Need::GeminiKey { model } => key(model, "GEMINI_API_KEY (or GOOGLE_API_KEY)"),
            Need::OpenRouterKey { model } => key(model, OPENROUTER_KEY),
            Need::ChatGptLogin { model, problem } => format!(
                "{model} needs a ChatGPT login (`codex login`). {}. Or {setup}",
                crate::ui::sentence(problem)
            ),
            Need::ClaudeCode {
                model,
                problem: claude_code::Problem::Missing,
            } => format!(
                "{model} runs in Claude Code, and there is no `claude` on the PATH. {}",
                crate::ui::sentence(claude_code::INSTALL)
            ),
            Need::ClaudeCode {
                model,
                problem: claude_code::Problem::SignedOut(path),
            } => format!(
                "{model} runs in Claude Code ({}), which isn't signed in. Sign in with `claude auth login`",
                path.display()
            ),
            Need::ClaudeCode {
                problem: claude_code::Problem::Outdated { version },
                ..
            } => claude_code::outdated_text(version),
            Need::Antigravity { problem, .. } => antigravity::problem_text(problem),
        }
    }
}

/// Whether the setup screen can be shown, meaning standard input and output are a
/// terminal.
#[cfg(feature = "tui")]
pub fn can_ask() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// An API key Arko takes on the setup screen and in the keys menu.
#[derive(Debug, PartialEq, Eq)]
pub struct Key {
    /// The provider, as the keys menu names it ("Anthropic").
    pub provider: &'static str,
    /// The provider as `/keys add` takes it ("anthropic").
    pub id: &'static str,
    pub name: &'static str,
    /// What it is, with its article ("an Anthropic API key").
    pub what: &'static str,
    /// Where to get one.
    pub from: &'static str,
    /// How its keys start.
    pub prefix: &'static str,
    /// What it is for, as a sentence.
    pub purpose: &'static str,
}

pub const ANTHROPIC: Key = Key {
    provider: "Anthropic",
    id: "anthropic",
    name: ANTHROPIC_KEY,
    what: "an Anthropic API key",
    from: "console.anthropic.com",
    prefix: "sk-ant-",
    purpose: "For Claude models on the Anthropic API, billed per token.",
};
pub const OPENAI: Key = Key {
    provider: "OpenAI",
    id: "openai",
    name: OPENAI_KEY,
    what: "an OpenAI API key",
    from: "platform.openai.com/api-keys",
    prefix: "sk-",
    purpose: "For OpenAI models, billed per token.",
};
pub const GEMINI: Key = Key {
    provider: "Google",
    id: "gemini",
    name: GEMINI_KEY,
    what: "a Gemini API key",
    from: "aistudio.google.com/apikey",
    prefix: "AIza",
    purpose: "For Google's Gemini models, billed per token.",
};
pub const OPENROUTER: Key = Key {
    provider: "OpenRouter",
    id: "openrouter",
    name: OPENROUTER_KEY,
    what: "an OpenRouter API key",
    from: "openrouter.ai/keys",
    prefix: "sk-or-",
    purpose: "For the models OpenRouter serves (openrouter:<slug>), billed per token.",
};
pub const VOYAGE: Key = Key {
    provider: "Voyage",
    id: "voyage",
    name: VOYAGE_KEY,
    what: "a Voyage API key",
    from: "dashboard.voyageai.com",
    prefix: "pa-",
    purpose: "The search indexes embed with it, to search by meaning.",
};
impl Key {
    /// Returns what it is for in a few words ("Claude models"), as the keys
    /// menu says it beside a key that isn't set.
    pub fn uses(&self) -> &'static str {
        match self.id {
            "anthropic" => "Claude models",
            "openai" => "GPT models",
            "gemini" => "Gemini models",
            "openrouter" => "openrouter: models",
            "voyage" => "Search indexes",
            _ => self.purpose,
        }
    }
}

/// The API keys, in the keys menu's order.
pub const KEYS: [&Key; 5] = [&ANTHROPIC, &OPENAI, &GEMINI, &OPENROUTER, &VOYAGE];

/// The key `/keys add` and `/keys remove` name, one of `anthropic`, `openai`,
/// `gemini` (or `google`), `openrouter`, or `voyage`.
pub fn key_named(word: &str) -> Option<&'static Key> {
    let word = word.trim().to_ascii_lowercase();
    let word = if word == "google" { "gemini" } else { &word };
    KEYS.into_iter().find(|key| key.id == word)
}

/// Where the key in use comes from, as the keys menu says it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeySource {
    /// The keyring, where the setup screen and the keys menu save keys.
    Keyring,
    /// Arko's environment, where no key is saved.
    Environment,
}

/// An API key as the keys menu shows it, without its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyState {
    pub key: &'static Key,
    /// The key in use, masked as its prefix and its last four characters
    /// (`sk-…wxyz`), or `None` when none is set.
    pub masked: Option<String>,
    /// The variable it is read from, such as GOOGLE_API_KEY for a Gemini key
    /// under its older name.
    pub variable: &'static str,
    pub source: Option<KeySource>,
    /// A variable the environment sets too, which isn't used, since Arko
    /// saved a key in the keyring.
    pub unused: Option<&'static str>,
}

impl KeyState {
    /// Whether the keys menu can remove it, which it can when Arko saved it.
    #[cfg(feature = "tui")]
    pub fn removable(&self) -> bool {
        self.source == Some(KeySource::Keyring)
    }
}

/// Every API key's state, in the keys menu's order.
pub fn key_states() -> Vec<KeyState> {
    KEYS.into_iter().map(key_state).collect()
}

/// The API keys for the sessions of Arko's folder `root`, as
/// [`key_states`] gives them, read from the environment and the keyring as
/// they are now. What this process reads otherwise ([`use_env`]) stays as
/// it is. It may wait for the keyring, so call it off a UI thread.
pub fn key_states_in(root: &Path) -> Vec<KeyState> {
    keys_in(root).states
}

/// The API keys of an Arko folder and the keyring's state, from one read of
/// the keyring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeysRead {
    /// Every API key's state, in the keys menu's order.
    pub states: Vec<KeyState>,
    /// Why the keyring can't be used, when it can't ([`keyring_note`]).
    pub keyring: Option<KeyringNote>,
}

/// Returns API key states for `root` ([`key_states_in`]) and the keyring
/// status ([`keyring_note_in`]) with one keyring read. The user needs to
/// unlock it at most once. Call this off the UI thread because it can
/// block.
pub fn keys_in(root: &Path) -> KeysRead {
    crate::keyring::load(root, true);
    crate::context::with_env(Env::for_folder_in(None, true, Some(root)), || KeysRead {
        states: key_states(),
        keyring: keyring_note(),
    })
}

/// `key`'s state now.
pub fn key_state(key: &'static Key) -> KeyState {
    match in_use(key) {
        None => KeyState {
            key,
            masked: None,
            variable: key.name,
            source: None,
            unused: None,
        },
        Some(in_use) => KeyState {
            key,
            masked: Some(masked(&in_use.value, key.prefix)),
            variable: in_use.variable,
            source: Some(in_use.source),
            unused: in_use.unused,
        },
    }
}

/// The value of `key` in use (for the session's model client and search
/// indexes), if one is set.
pub fn key_value(key: &Key) -> Option<String> {
    in_use(key).map(|in_use| in_use.value)
}

/// The key in use for one of [`KEYS`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct InUse {
    /// The variable it is read as.
    variable: &'static str,
    value: String,
    source: KeySource,
    /// A variable the environment sets too, which isn't used.
    unused: Option<&'static str>,
}

/// The key in use for `key`, as every part of Arko reads it ([`in_use_with`]).
fn in_use(key: &Key) -> Option<InUse> {
    let env = current();
    in_use_with(key, &environment, &|name| env.saved(name))
}

/// The key in use for `key`, which is the one Arko saved in the keyring
/// (`saved`), else the one the environment (`environment`) sets. A key saved
/// in Arko is the choice for Arko, and a variable in the environment is
/// often meant for other programs, so it serves where none is saved, such
/// as on a server. A Gemini key is read from the environment as
/// GOOGLE_API_KEY first, a name it is never saved under.
fn in_use_with(
    key: &Key,
    environment: &dyn Fn(&str) -> Option<String>,
    saved: &dyn Fn(&str) -> Option<String>,
) -> Option<InUse> {
    let names: &[&'static str] = if key.name == GEMINI_KEY {
        &[GOOGLE_KEY, GEMINI_KEY]
    } else {
        std::slice::from_ref(&key.name)
    };
    let set = names
        .iter()
        .find_map(|name| environment(name).map(|value| (*name, value)));
    match saved(key.name) {
        Some(value) => Some(InUse {
            variable: key.name,
            value,
            source: KeySource::Keyring,
            unused: set.map(|(name, _)| name),
        }),
        None => set.map(|(variable, value)| InUse {
            variable,
            value,
            source: KeySource::Environment,
            unused: None,
        }),
    }
}

/// The environment's `name`, when it is set to something.
fn environment(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

/// `value` as Arko shows a key, meaning its provider's `prefix` (when it starts with
/// it) and its last 4 characters, `sk-ant-…a1b2`. A short key shows no end.
pub fn masked(value: &str, prefix: &str) -> String {
    let start = if value.starts_with(prefix) {
        prefix
    } else {
        ""
    };
    let count = value.chars().count();
    if count >= start.chars().count() + 12 {
        let end: String = value.chars().skip(count - 4).collect();
        format!("{start}…{end}")
    } else {
        format!("{start}…")
    }
}

/// Why `value` (pasted as `key`) can't be it, because it has spaces, or it is
/// another provider's key.
pub fn check_pasted(value: &str, key: &Key) -> Result<(), String> {
    if value.chars().any(char::is_whitespace) {
        return Err("An API key has no spaces in it. Paste it again.".into());
    }
    if let Some(other) = mistaken_for(value, key) {
        return Err(format!(
            "That looks like {} (it starts with {}), not {}. Paste the {}.",
            other.what,
            other.prefix,
            key.what,
            without_article(key.what)
        ));
    }
    Ok(())
}

/// What saving a key says, meaning what was done, and a note on a key the
/// environment sets, which isn't used.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Saved {
    pub said: String,
    pub note: Option<String>,
}

/// Saves `value` as `key` in the keyring for sessions that share this
/// Arko folder. The setup screen uses the same store. If the keyring is
/// unavailable or refuses the request, Arko saves nothing and returns an
/// error explaining what to do.
pub fn save_key(key: &'static Key, value: &str) -> Result<Saved, String> {
    let env = current();
    let root = env
        .root()
        .ok_or_else(|| "Arko's folder isn't known. Set ARKO_HOME".to_string())?;
    match crate::keyring::save(root, key.name, value) {
        Ok(()) => Ok(saved_text(key, &environment)),
        Err(crate::keyring::Problem::Unreachable(_)) => Err(no_keyring(key.name)),
        Err(crate::keyring::Problem::Failed(why)) => Err(format!(
            "couldn't save the key in {} ({why}). Unlock it and try again, or set {} in the environment",
            crate::keyring::NAME,
            key.name
        )),
    }
}

/// Explains how to supply a key without a keyring.
fn no_keyring(name: &str) -> String {
    format!(
        "no keyring is reachable here, so Arko can't save the key. Set {name} in the environment instead"
    )
}

/// Removes `key` from the keyring if Arko saved the key in use
/// ([`KeyState::removable`]). Returns the new state, including any
/// replacement from the environment.
pub fn remove_key(key: &'static Key) -> Result<KeyState, String> {
    let state = key_state(key);
    match &state.source {
        Some(KeySource::Keyring) => {}
        None => return Err(format!("No {} is set.", without_article(key.what))),
        Some(source) => {
            return Err(format!(
                "Arko didn't save this key. It comes from {}, so change it there.",
                source_text(source, state.variable)
            ));
        }
    }
    let env = current();
    let root = env
        .root()
        .ok_or_else(|| "Arko's folder isn't known. Set ARKO_HOME".to_string())?;
    crate::keyring::delete(root, state.variable).map_err(|problem| {
        let why = match problem {
            crate::keyring::Problem::Unreachable(why) | crate::keyring::Problem::Failed(why) => why,
        };
        format!(
            "couldn't remove the key from {} ({why})",
            crate::keyring::NAME
        )
    })?;
    Ok(key_state(key))
}

/// Where a key comes from, as a sentence names it, such as "ANTHROPIC_API_KEY in
/// Arko's environment".
pub fn source_text(source: &KeySource, variable: &str) -> String {
    match source {
        KeySource::Keyring => format!("{variable} in {}", crate::keyring::NAME),
        KeySource::Environment => format!("{variable} in Arko's environment"),
    }
}

/// What the setup screen's menu offers.
#[cfg(feature = "tui")]
#[derive(Clone, Copy)]
enum Choice {
    Key(&'static Key),
    ChatGptLogin,
    ClaudeCode,
    Antigravity,
}

/// The menu, with what each choice is for.
#[cfg(feature = "tui")]
const MENU: [(Choice, &str); 8] = [
    (
        Choice::Key(&ANTHROPIC),
        "Paste an Anthropic API key, for Claude models (billed per token)",
    ),
    (
        Choice::ChatGptLogin,
        "Give the path to a Codex auth.json with a ChatGPT login, for OpenAI models on your ChatGPT plan",
    ),
    (
        Choice::Key(&OPENAI),
        "Paste an OpenAI API key, for OpenAI models (billed per token)",
    ),
    (
        Choice::Key(&GEMINI),
        "Paste a Gemini API key, for Google's Gemini models (billed per token)",
    ),
    (
        Choice::Key(&OPENROUTER),
        "Paste an OpenRouter API key, for the models OpenRouter serves (-m openrouter:<slug>)",
    ),
    (
        Choice::ClaudeCode,
        "Use Claude Code, for Claude models on your Claude plan (-m cc:opus)",
    ),
    (
        Choice::Antigravity,
        "Use Antigravity on your Google AI plan (-m agy:neon)",
    ),
    (
        Choice::Key(&VOYAGE),
        "Paste a Voyage API key, for semantic search in the search indexes",
    ),
];

/// The setup screen asks for what `need` names (anything with `None` or
/// `Need::Any`), saves it (a key in the keyring, a ChatGPT login in Arko's
/// folder) and uses it in this run. An error when the user quits.
#[cfg(feature = "tui")]
pub fn setup(need: Option<&Need>) -> Result<(), String> {
    let out = Output::new(None, false);
    out.line("");
    out.line(&out.bold("Arko setup"));
    match need {
        None => {
            out.line(&out.dim("Credentials now"));
            let key = |name: &str| match lookup(name) {
                None => "not set".to_string(),
                Some((_, source)) => format!("set ({})", describe(&source)),
            };
            out.line(&format!("  Anthropic API key   {}", key(ANTHROPIC_KEY)));
            let login = codex_auth(None)
                .or_else(|| crate::credentials::codex_own_login().filter(|path| path.is_file()))
                .map_or("none found".to_string(), |path| path.display().to_string());
            out.line(&format!("  ChatGPT login       {login}"));
            out.line(&format!("  OpenAI API key      {}", key(OPENAI_KEY)));
            let gemini = match in_use(&GEMINI) {
                Some(in_use) if in_use.variable == GOOGLE_KEY => {
                    "set as GOOGLE_API_KEY (from the environment)".to_string()
                }
                _ => key(GEMINI_KEY),
            };
            out.line(&format!("  Gemini API key      {gemini}"));
            out.line(&format!("  OpenRouter API key  {}", key(OPENROUTER_KEY)));
            let claude = match claude_code::check() {
                Ok(ready) => format!("{}, {}", ready.path.display(), ready.describe()),
                Err(claude_code::Problem::Missing) => "not installed".to_string(),
                Err(claude_code::Problem::SignedOut(path)) => {
                    format!("not signed in ({})", path.display())
                }
                Err(claude_code::Problem::Outdated { version }) => {
                    format!("{version}, too old (update it with `claude update`)")
                }
            };
            out.line(&format!("  Claude Code         {claude}"));
            let agy = antigravity::check_at_setup()?;
            let status = antigravity::status_text(&agy);
            out.line(&format!("  Antigravity         {status}"));
            let voyage = match lookup(VOYAGE_KEY) {
                None => "not set (search indexes are keyword-only)".to_string(),
                Some((_, source)) => format!("set ({})", describe(&source)),
            };
            out.line(&format!("  Voyage API key      {voyage}"));
        }
        Some(Need::Any) => out.line(
            "No sign-in or API key found.",
        ),
        Some(Need::AnthropicKey { model }) => out.line(&format!(
            "{model} needs an Anthropic API key, and ANTHROPIC_API_KEY isn't set in the environment or the keyring."
        )),
        Some(Need::OpenAiKey { model }) => out.line(&format!(
            "{model} needs an OpenAI API key. Set OPENAI_API_KEY in the environment or the keyring."
        )),
        Some(Need::GeminiKey { model }) => out.line(&format!(
            "{model} needs a Gemini API key, and neither GEMINI_API_KEY nor GOOGLE_API_KEY is set in the environment or the keyring."
        )),
        Some(Need::OpenRouterKey { model }) => out.line(&format!(
            "{model} needs an OpenRouter API key, and OPENROUTER_API_KEY isn't set in the environment or the keyring."
        )),
        Some(Need::ChatGptLogin { model, problem }) => {
            out.line(&format!(
                "{model} needs a ChatGPT login. {}",
                crate::ui::sentence(problem)
            ));
            out.line(&out.dim(
                "A model named with openai: uses an API key instead and bills per token.",
            ));
        }
        Some(Need::ClaudeCode { model, problem }) => out.line(&match problem {
            claude_code::Problem::Missing => format!(
                "{model} runs in Claude Code, and there is no `claude` on the PATH."
            ),
            claude_code::Problem::SignedOut(path) => format!(
                "{model} runs in Claude Code ({}), which isn't signed in.",
                path.display()
            ),
            claude_code::Problem::Outdated { version } => claude_code::outdated_text(version),
        }),
        Some(Need::Antigravity { model, .. }) => {
            out.line(&format!("{model} runs in Antigravity."));
        }
    }
    out.line("");
    let mut editor = Prompt::editor()?;
    let choice = match need {
        Some(Need::AnthropicKey { .. }) => Choice::Key(&ANTHROPIC),
        Some(Need::OpenAiKey { .. }) => Choice::Key(&OPENAI),
        Some(Need::GeminiKey { .. }) => Choice::Key(&GEMINI),
        Some(Need::OpenRouterKey { .. }) => Choice::Key(&OPENROUTER),
        Some(Need::ChatGptLogin { .. }) => Choice::ChatGptLogin,
        Some(Need::ClaudeCode { problem, .. }) => {
            out.line(&out.dim(
                "(For another provider instead, quit (q) and start Arko with --setup, or with -m and another model.)",
            ));
            return ask_claude_code(&out, &mut editor, Some(problem.clone()));
        }
        Some(Need::Antigravity { problem, .. }) => {
            return ask_antigravity(&out, &mut editor, Some(problem));
        }
        None | Some(Need::Any) => {
            // The Voyage key is no model's credential, so it is offered on its own.
            let offered = if need.is_none() {
                MENU.len()
            } else {
                MENU.len() - 1
            };
            for (number, (_, text)) in MENU.iter().take(offered).enumerate() {
                out.line(&format!("  {}  {text}", number + 1));
            }
            out.line("  q  Quit");
            let prompt = format!("Which one (1-{offered}, or q to quit)? ");
            loop {
                let line = read(&mut editor, &prompt, "", false)?;
                match line.trim() {
                    "" | "q" | "Q" => return Err(cancelled()),
                    number => {
                        if let Some(choice) = number
                            .parse::<usize>()
                            .ok()
                            .filter(|number| (1..=offered).contains(number))
                            .map(|number| MENU[number - 1].0)
                        {
                            break choice;
                        }
                    }
                }
            }
        }
    };
    match choice {
        Choice::Key(key) => ask_key(&out, &mut editor, key),
        Choice::ChatGptLogin => ask_login(&out, &mut editor),
        Choice::ClaudeCode => ask_claude_code(&out, &mut editor, None),
        Choice::Antigravity => ask_antigravity(&out, &mut editor, None),
    }
}

fn describe(source: &Source) -> String {
    match source {
        Source::Environment => "from the environment".into(),
        Source::DotEnv(path) => format!("from {}", path.display()),
        Source::Keyring => format!("saved in {}", crate::keyring::NAME),
    }
}

#[cfg(feature = "tui")]
fn cancelled() -> String {
    "setup cancelled".into()
}

/// Asks for `key`, saves it in the keyring, and uses it in this run. Where
/// no keyring is reachable, it says to set the key in the environment.
#[cfg(feature = "tui")]
fn ask_key(out: &Output, editor: &mut Editor, key: &'static Key) -> Result<(), String> {
    let note = keyring_note();
    if note.as_ref().is_some_and(|note| note.unreachable) {
        return Err(no_keyring(key.name));
    }
    out.line(&out.dim(&format!(
        "Paste {} (from {}). The input is hidden, and an empty line quits.",
        key.what, key.from
    )));
    if let Some(note) = note {
        out.line(&out.dim(&note.text));
    }
    let value = ask_value(out, editor, key)?;
    if let Some(note) = prefix_note(&value, key) {
        out.line(&out.warn(&note));
    }
    show_saved(out, &save_key(key, &value)?);
    Ok(())
}

/// What `/keys` and the setup screen say when the keyring can't be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyringNote {
    pub text: String,
    /// No keyring is reachable, so no key can be saved.
    pub unreachable: bool,
}

/// [`keyring_note`] for Arko's folder `root`, as the keyring was last read
/// (as a session started there, say), or read now the first time. An app
/// asks it before it offers to save a key. [`keys_in`] reads the keyring
/// again. It may wait for the keyring, so call it off a UI thread.
pub fn keyring_note_in(root: &Path) -> Option<KeyringNote> {
    crate::keyring::load(root, false);
    crate::context::with_env(Env::for_folder_in(None, true, Some(root)), keyring_note)
}

/// Why the keyring of the session's Arko folder can't be used, when it
/// can't, as `/keys` and the setup screen say it. With no keyring
/// reachable, no key can be saved. A keyring that couldn't be read (one
/// that stayed locked) leaves out the keys saved there.
pub(crate) fn keyring_note() -> Option<KeyringNote> {
    let env = current();
    Some(match crate::keyring::problem(env.root()?)? {
        crate::keyring::Problem::Unreachable(_) => KeyringNote {
            text: "No keyring is reachable here, so Arko can't save keys. Set them in the environment instead.".into(),
            unreachable: true,
        },
        crate::keyring::Problem::Failed(why) => KeyringNote {
            text: format!(
                "Couldn't read {} ({why}), so the keys saved there aren't used.",
                crate::keyring::NAME
            ),
            unreachable: false,
        },
    })
}

/// Reads `key` with the input hidden until it looks like one, with an error when
/// the line is empty or the user presses Ctrl-C.
#[cfg(feature = "tui")]
fn ask_value(out: &Output, editor: &mut Editor, key: &Key) -> Result<String, String> {
    let prompt = format!("{}: ", capitalized(key.what));
    loop {
        let value = read(editor, &prompt, "", true)?;
        let value = value.trim();
        if value.is_empty() {
            return Err(cancelled());
        }
        match check_pasted(value, key) {
            Ok(()) => return Ok(value.to_string()),
            Err(problem) => out.line(&out.warn(&problem)),
        }
    }
}

/// The note on a key that doesn't start as `key`'s do.
pub fn prefix_note(value: &str, key: &Key) -> Option<String> {
    (!value.starts_with(key.prefix)).then(|| {
        format!(
            "{}s start with {}, and this one doesn't, so requests may be refused.",
            capitalized(without_article(key.what)),
            key.prefix
        )
    })
}

/// The line prompt's `/keys add` reads `key` with the input hidden, as the
/// setup screen does. `None` when the user leaves it empty or presses
/// Ctrl-C.
#[cfg(feature = "tui")]
pub fn read_key(out: &Output, key: &Key) -> Result<Option<String>, String> {
    out.line(&out.dim(&format!(
        "Paste {} (from {}). The input is hidden, and an empty line goes back.",
        key.what, key.from
    )));
    let mut editor = Prompt::editor()?;
    match ask_value(out, &mut editor, key) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error == cancelled() => Ok(None),
        Err(error) => Err(error),
    }
}

/// The other provider's key `value` looks like, when it has that key's
/// longer prefix, such as an Anthropic key pasted where an OpenAI one goes.
fn mistaken_for(value: &str, key: &Key) -> Option<&'static Key> {
    KEYS.into_iter()
        .filter(|other| other.name != key.name && value.starts_with(other.prefix))
        .filter(|other| other.prefix.len() > key.prefix.len() || !value.starts_with(key.prefix))
        .max_by_key(|other| other.prefix.len())
}

/// "an OpenAI API key" without its article, as "OpenAI API key".
fn without_article(what: &str) -> &str {
    what.split_once(' ').map_or(what, |(_, rest)| rest)
}

/// "OpenAI API key" as a prompt starts it, with a capital and without its
/// article.
fn capitalized(what: &str) -> String {
    let what = without_article(what);
    let mut chars = what.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Checks Claude Code until it is installed and signed in, while the user
/// sets it up in another terminal. `known` is what a check before found,
/// which the screen has said already.
#[cfg(feature = "tui")]
fn ask_claude_code(
    out: &Output,
    editor: &mut Editor,
    known: Option<claude_code::Problem>,
) -> Result<(), String> {
    let (mut problem, mut said) = match known {
        Some(problem) => (problem, true),
        None => match claude_code::check() {
            Ok(ready) => return claude_code_ready(out, &ready),
            Err(problem) => (problem, false),
        },
    };
    let mut instructed = None;
    loop {
        // What is wrong and what to do, once for each problem.
        if instructed.as_ref() != Some(&problem) {
            match &problem {
                claude_code::Problem::Missing => {
                    if !said {
                        out.line("Claude Code isn't installed (there is no `claude` on the PATH).");
                    }
                    out.line(&format!("In another terminal, {}.", claude_code::INSTALL));
                    out.line(&out.dim(
                        "If the installer adds a folder to your PATH, quit (q) and start Arko again from a new terminal.",
                    ));
                }
                claude_code::Problem::SignedOut(path) => {
                    if !said {
                        out.line(&format!(
                            "Claude Code ({}) isn't signed in.",
                            path.display()
                        ));
                    }
                    out.line(
                        "In another terminal, sign in with `claude auth login`, with the Claude account whose plan Arko should use.",
                    );
                }
                claude_code::Problem::Outdated { version } => {
                    if !said {
                        out.line(&claude_code::outdated_text(version));
                    }
                    out.line("In another terminal, update it with `claude update`.");
                }
            }
            instructed = Some(problem.clone());
            said = false;
        }
        let line = read(
            editor,
            "Press Enter to check again, or q to quit. ",
            "",
            false,
        )?;
        if matches!(line.trim(), "q" | "Q") {
            return Err(cancelled());
        }
        match claude_code::check() {
            Ok(ready) => return claude_code_ready(out, &ready),
            Err(still) if still == problem => out.line(&out.warn(match still {
                claude_code::Problem::Missing => "Not yet. There is still no `claude` on the PATH.",
                claude_code::Problem::SignedOut(_) => "Not yet. Claude Code still isn't signed in.",
                claude_code::Problem::Outdated { .. } => "Not yet. Claude Code is still too old.",
            })),
            Err(other) => problem = other,
        }
    }
}

#[cfg(feature = "tui")]
fn claude_code_ready(out: &Output, ready: &claude_code::Ready) -> Result<(), String> {
    out.line(&format!(
        "Claude Code ({}) is ready and {}. Arko runs Claude models in it with -m cc:opus or -m cc:fable.",
        ready.path.display(),
        ready.describe()
    ));
    if let Some(warning) = ready.warning() {
        out.line(&out.warn(&warning));
    }
    out.line("");
    Ok(())
}

#[cfg(feature = "tui")]
fn ask_antigravity(
    out: &Output,
    editor: &mut Editor,
    known: Option<&antigravity::Problem>,
) -> Result<(), String> {
    let mut problem = known.cloned();
    loop {
        if problem.is_none() {
            let status = antigravity::check_at_setup()?;
            match status.as_ref() {
                Ok(_) => {
                    out.line(&format!(
                        "Antigravity is {}.",
                        antigravity::status_text(&status)
                    ));
                    return Ok(());
                }
                Err(found) => problem = Some(found.clone()),
            }
        }
        if let Some(problem) = problem.take() {
            out.line(&out.warn(&antigravity::problem_text(&problem)));
        }
        let line = read(
            editor,
            "Press Enter to check again, or q to quit. ",
            "",
            false,
        )?;
        if matches!(line.trim(), "q" | "Q") {
            return Err(cancelled());
        }
    }
}

#[cfg(feature = "tui")]
fn ask_login(out: &Output, editor: &mut Editor) -> Result<(), String> {
    out.line(&out.dim(
        "Give the path to a Codex auth.json holding a ChatGPT login (`codex login` writes ~/.codex/auth.json). Tab completes, and an empty line quits.",
    ));
    let initial = crate::credentials::codex_own_login()
        .filter(|path| path.is_file())
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let path = loop {
        let line = read(editor, "auth.json path › ", &initial, false)?;
        let line = line.trim();
        if line.is_empty() {
            return Err(cancelled());
        }
        let path = std::path::absolute(expand_home(line)).unwrap_or_else(|_| line.into());
        match check_login(&path) {
            Ok(()) => break path,
            Err(error) => out.line(&out.warn(&format!(
                "Could not use {} ({error}). Try another path.",
                path.display()
            ))),
        }
    };
    let root = current()
        .root()
        .map(Path::to_path_buf)
        .ok_or_else(|| "Arko's folder isn't known. Set ARKO_HOME".to_string())?;
    with_logins_file(&root, || save_logins(&root, &[path]))?;
    out.line(&format!("Saved in {}.", root.join(LOGINS_FILE).display()));
    out.line("");
    Ok(())
}

/// Says where the key was saved, and which key in the environment it is used
/// in place of.
#[cfg(feature = "tui")]
fn show_saved(out: &Output, saved: &Saved) {
    out.line(&saved.said);
    if let Some(note) = &saved.note {
        out.line(&out.warn(note));
    }
    out.line("");
}

/// What saving `key` says, with the variable the environment sets too,
/// which Arko doesn't use while a key is saved.
fn saved_text(key: &Key, environment: &dyn Fn(&str) -> Option<String>) -> Saved {
    let unused =
        in_use_with(key, environment, &|_| Some(String::new())).and_then(|in_use| in_use.unused);
    Saved {
        said: format!("Saved as {} in {}.", key.name, crate::keyring::NAME),
        note: unused.map(|name| format!("Arko uses this key, not {name} in your environment.")),
    }
}

/// Writes `text` to `path` through a temporary file of its own beside it,
/// readable only by the user, renamed into place.
fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    // A temporary file of the same name left by a process that ended (its
    // ID used again) is passed over for the next name.
    let mut count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (temporary, file) = loop {
        let temporary = path.with_file_name(format!("{name}.{}.{count}.tmp", std::process::id()));
        match options.open(&temporary) {
            Ok(file) => break (temporary, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            Err(error) => return Err(error),
        }
    };
    let written = {
        use std::io::Write;
        let mut file = file;
        file.write_all(text.as_bytes())
    }
    .and_then(|()| std::fs::rename(&temporary, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// What to say as a session starts when the `.env` in Arko's folder `root`
/// still holds API keys, where an earlier Arko saved them. Arko reads keys
/// from the keyring and the environment only, so they're named, with where
/// to add them. That is `keys_place` (where the front end adds keys, see
/// [`Options::keys_place`](crate::Options::keys_place)), else `/keys`, or
/// the environment where no keyring is reachable.
pub(crate) fn old_keys_notice(root: &Path, keys_place: Option<&str>) -> Option<String> {
    let dotenv = root.join(".env");
    let text = std::fs::read_to_string(&dotenv).ok()?;
    let mut names: Vec<String> = Vec::new();
    for (name, value) in dotenvy::from_read_iter(text.as_bytes()).filter_map(Result::ok) {
        if SECRETS.contains(&name.as_str()) && !value.trim().is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    if names.is_empty() {
        return None;
    }
    let add = match crate::keyring::problem(root) {
        Some(crate::keyring::Problem::Unreachable(_)) => {
            "No keyring is reachable here, so set them in the environment".to_string()
        }
        _ => match keys_place {
            Some(place) => format!("Add them in {place}"),
            None => "Add them with /keys".to_string(),
        },
    };
    Some(format!(
        "Arko no longer reads API keys from {} ({}). {add}, then take them out of the file.",
        dotenv.display(),
        names.join(", ")
    ))
}

#[cfg(feature = "tui")]
type Editor = rustyline::Editor<Prompt, rustyline::history::DefaultHistory>;

/// The setup screen's prompts, where file names complete and a key is hidden.
#[cfg(feature = "tui")]
struct Prompt {
    files: FilenameCompleter,
    hidden: bool,
}

#[cfg(feature = "tui")]
impl Prompt {
    fn editor() -> Result<Editor, String> {
        let config = rustyline::Config::builder().auto_add_history(false).build();
        let mut editor = Editor::with_config(config).map_err(|error| error.to_string())?;
        editor.set_helper(Some(Prompt {
            files: FilenameCompleter::new(),
            hidden: false,
        }));
        Ok(editor)
    }
}

/// Reads a line, with an error when the user presses Ctrl-C or Ctrl-D.
#[cfg(feature = "tui")]
fn read(editor: &mut Editor, prompt: &str, initial: &str, hidden: bool) -> Result<String, String> {
    if let Some(helper) = editor.helper_mut() {
        helper.hidden = hidden;
    }
    // Masking is done by the highlighter, which colour settings would turn off.
    editor.set_color_mode(if hidden {
        ColorMode::Forced
    } else {
        ColorMode::Enabled
    });
    let line = editor.readline_with_initial(prompt, (initial, ""));
    match line {
        Ok(line) => Ok(line),
        Err(ReadlineError::Interrupted | ReadlineError::Eof) => Err(cancelled()),
        Err(error) => Err(format!("could not read the terminal ({error})")),
    }
}

#[cfg(feature = "tui")]
impl Completer for Prompt {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        context: &Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        if self.hidden {
            Ok((0, Vec::new()))
        } else {
            self.files.complete(line, pos, context)
        }
    }
}

#[cfg(feature = "tui")]
impl Hinter for Prompt {
    type Hint = String;
}

#[cfg(feature = "tui")]
impl Highlighter for Prompt {
    fn highlight<'l>(&self, line: &'l str, _pos: usize) -> Cow<'l, str> {
        if self.hidden {
            Cow::Owned("•".repeat(line.chars().count()))
        } else {
            Cow::Borrowed(line)
        }
    }

    fn highlight_char(&self, _line: &str, _pos: usize, kind: CmdKind) -> bool {
        self.hidden && kind != CmdKind::MoveCursor
    }
}

#[cfg(feature = "tui")]
impl Validator for Prompt {}

#[cfg(feature = "tui")]
impl Helper for Prompt {}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Each key says what it is for in a few words, and in a sentence.
    #[test]
    fn each_key_says_what_it_is_for_in_a_few_words() {
        for key in KEYS {
            assert!(key.uses().split_whitespace().count() <= 2, "{}", key.uses());
            assert!(key.purpose.ends_with('.'), "{}", key.purpose);
        }
        assert_eq!(OPENAI.uses(), "GPT models");
    }

    /// A Codex auth.json holding a login for `account`.
    pub(crate) fn write_login(path: &Path, account: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path,
            format!(
                r#"{{"auth_mode": "chatgpt", "tokens": {{"access_token": "access-{account}", "account_id": "{account}", "id_token": "id-{account}", "refresh_token": "refresh-{account}"}}}}"#
            ),
        )
        .unwrap();
    }

    /// The logins an Arko folder uses, as their files.
    fn login_files(root: &Path) -> Vec<PathBuf> {
        chatgpt_logins_in(root)
            .into_iter()
            .filter_map(|login| login.path)
            .collect()
    }

    /// The logins chosen are kept in order in Arko's folder, and a path an
    /// ARKO_CODEX_AUTH in a `.env` names reads relative to its file.
    #[test]
    fn the_chatgpt_logins_are_an_ordered_list_kept_in_arkos_folder() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        let (one, two, again) = (
            temp.path().join("one/auth.json"),
            temp.path().join("two/auth.json"),
            temp.path().join("again/auth.json"),
        );
        write_login(&one, "account-1");
        write_login(&two, "account-2");
        write_login(&again, "account-1");
        let mut changes = login_changes();

        // One path is saved as it was.
        set_chatgpt_login(&root, &one).unwrap();
        assert_eq!(saved_logins(&root), Some(vec![one.clone()]));
        assert!(!root.join(".env").exists());
        assert_eq!(login_files(&root), std::slice::from_ref(&one));
        // A path written relative to a .env.
        let older = temp.path().join("older");
        std::fs::create_dir_all(&older).unwrap();
        std::fs::write(
            older.join(".env"),
            "ARKO_CODEX_AUTH=sub/auth.json
",
        )
        .unwrap();
        let read = read_dotenv(&older.join(".env"));
        assert_eq!(login_paths(&read[0].1, None), [older.join("sub/auth.json")]);

        // More are added after it, and the list reads back in order.
        add_chatgpt_login(&root, &two).unwrap();
        assert_eq!(login_files(&root), [one.clone(), two.clone()]);
        assert_eq!(saved_logins(&root), Some(vec![one.clone(), two.clone()]));
        // A path that is there already, or another file of an account that
        // is, is refused.
        assert!(
            add_chatgpt_login(&root, &two)
                .unwrap_err()
                .contains("already")
        );
        assert!(
            add_chatgpt_login(&root, &again)
                .unwrap_err()
                .contains("same ChatGPT account")
        );
        assert!(
            add_chatgpt_login(&root, &temp.path().join("none/auth.json"))
                .unwrap_err()
                .contains("Could not use")
        );

        // A path that holds the separator of a list of paths joins too.
        let odd = temp.path().join("odd:folder;x/auth.json");
        write_login(&odd, "account-3");
        add_chatgpt_login(&root, &odd).unwrap();
        assert_eq!(login_files(&root), [one.clone(), two.clone(), odd.clone()]);
        remove_chatgpt_login(&root, &odd).unwrap();

        // One is put first, then removed.
        first_chatgpt_login(&root, &two).unwrap();
        assert_eq!(login_files(&root), [two.clone(), one.clone()]);
        assert!(
            first_chatgpt_login(&root, &again)
                .unwrap_err()
                .contains("isn't in the list")
        );
        remove_chatgpt_login(&root, &two).unwrap();
        assert_eq!(login_files(&root), std::slice::from_ref(&one));
        assert_eq!(saved_logins(&root), Some(vec![one.clone()]));
        // The last one removed goes back to Codex's own login.
        if std::env::var_os(CODEX_AUTH).is_none() {
            remove_chatgpt_login(&root, &one).unwrap();
            assert!(
                chatgpt_logins_in(&root)
                    .iter()
                    .all(|login| login.source == LoginSource::Default)
            );
            assert_eq!(saved_logins(&root), None);
            assert!(!root.join(LOGINS_FILE).exists());
        }

        // The sessions of the folder heard of every change.
        let mut heard = 0;
        loop {
            match changes.try_recv() {
                Ok(heard_root) => heard += usize::from(heard_root == root),
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
                Err(_) => break,
            }
        }
        assert!(heard >= 1, "{heard}");
    }

    /// The ChatGPT login says where Arko reads it and whether it holds a
    /// login it can use.
    #[test]
    fn the_chatgpt_login_says_where_it_is_and_whether_it_works() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("auth.json");
        let login = chatgpt_login(Some(&path));
        assert_eq!(
            (login.source, login.state),
            (LoginSource::Flag, LoginState::Missing)
        );
        std::fs::write(&path, "{}").unwrap();
        assert!(matches!(
            chatgpt_login(Some(&path)).state,
            LoginState::Invalid(_)
        ));
        std::fs::write(
            &path,
            r#"{"auth_mode": "chatgpt", "tokens": {"access_token": "access-1", "account_id": "account-1", "id_token": "id-1", "refresh_token": "refresh-1"}}"#,
        )
        .unwrap();
        let login = chatgpt_login(Some(&path));
        assert_eq!(login.path.as_deref(), Some(path.as_path()));
        assert_eq!(login.state, LoginState::Ready);
    }

    /// Settings in the working directory's `.env` take precedence over
    /// those beside the executable. The path to Arko's own `.env` depends
    /// on the Arko folder passed to the session.
    #[test]
    fn a_env_beside_the_program_is_read() {
        if std::env::var_os(crate::remote::HOST_VARIABLE).is_some() {
            return; // (Set in this process, so it comes first.)
        }
        let temp = tempfile::tempdir().unwrap();
        let program = temp.path().join("bin").join("arko");
        std::fs::create_dir_all(program.parent().unwrap()).unwrap();
        std::fs::write(
            program.with_file_name(".env"),
            format!("{}=beside\n", crate::remote::HOST_VARIABLE),
        )
        .unwrap();
        let work = temp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let root = temp.path().join("arko");
        let env = Env::for_program(Some(&work), Some(&program), Some(&root));
        assert_eq!(
            env.var(crate::remote::HOST_VARIABLE).as_deref(),
            Some("beside")
        );
        assert_eq!(env.arko_dotenv(), Ok(root.join(".env")));
        std::fs::write(
            work.join(".env"),
            format!("{}=work\n", crate::remote::HOST_VARIABLE),
        )
        .unwrap();
        let env = Env::for_program(Some(&work), Some(&program), Some(&root));
        assert_eq!(
            env.var(crate::remote::HOST_VARIABLE).as_deref(),
            Some("work")
        );
        let without = Env::for_program(Some(&temp.path().join("elsewhere")), None, Some(&root));
        assert_eq!(without.var(crate::remote::HOST_VARIABLE), None);
    }

    /// A session reads the nearest `.env` in its folder or a parent first,
    /// then the one beside Arko's program, then Arko's own, each once, so a
    /// setting comes from the first that sets it. Another folder reads its
    /// own.
    #[test]
    fn a_sessions_env_reads_its_folder_then_beside_the_program_then_arkos() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        let nested = project.join("src").join("deep");
        let other = temp.path().join("other");
        let empty = temp.path().join("empty");
        for folder in [
            &nested,
            &other,
            &empty,
            &temp.path().join("bin"),
            &temp.path().join("arko"),
        ] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let beside = temp.path().join("bin").join(".env");
        let arko = temp.path().join("arko").join(".env");
        std::fs::write(
            project.join(".env"),
            "ARKO_SHELL=powershell\nARKO_CACHE_1H=1\n",
        )
        .unwrap();
        std::fs::write(&beside, "ARKO_SHELL=cmd\nARKO_REMOTE_HOST=beside\n").unwrap();
        std::fs::write(&arko, "ARKO_REMOTE_HOST=arko\nARKO_OPENAI_AUTH=api-key\n").unwrap();
        std::fs::write(other.join(".env"), "ARKO_SHELL=cmd\n").unwrap();

        let paths = dotenv_paths(Some(&nested), Some(beside.clone()), Some(arko.clone()));
        assert_eq!(paths, [project.join(".env"), beside.clone(), arko.clone()]);
        let env = Env::read(&paths, Some(arko.clone()));
        let entry = |env: &Env, name: &str| env.file_entry(name);
        assert_eq!(
            entry(&env, SHELL),
            Some(("powershell".into(), project.join(".env")))
        );
        assert_eq!(
            entry(&env, CACHE_1H),
            Some(("1".into(), project.join(".env")))
        );
        assert_eq!(
            entry(&env, crate::remote::HOST_VARIABLE),
            Some(("beside".into(), beside.clone()))
        );
        assert_eq!(
            entry(&env, OPENAI_AUTH),
            Some(("api-key".into(), arko.clone()))
        );

        let other = Env::read(
            &dotenv_paths(Some(&other), None, Some(arko.clone())),
            Some(arko.clone()),
        );
        assert_eq!(
            entry(&other, SHELL).map(|(value, _)| value).as_deref(),
            Some("cmd")
        );
        assert_eq!(entry(&other, CACHE_1H), None);
        // No `.env` in the folder, and a file named twice is read once.
        assert_eq!(
            dotenv_paths(Some(&empty), Some(arko.clone()), Some(arko.clone())),
            [arko]
        );
    }

    #[test]
    fn a_dotenv_file_gives_only_the_known_settings() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".env");
        assert!(read_dotenv(&path).is_empty());
        std::fs::write(
            &path,
            "# keys\nAZURE_API_KEY=sk-azure\nANTHROPIC_API_KEY=\n",
        )
        .unwrap();
        assert!(read_dotenv(&path).is_empty());
        std::fs::write(
            &path,
            "OTHER=1\nexport ANTHROPIC_API_KEY=\"sk-ant-test\" # comment\nARKO_THEME=dark # comment\nARKO_CODEX_AUTH=auth.json\n",
        )
        .unwrap();
        // (An API key is never read from a file.)
        assert_eq!(
            read_dotenv(&path),
            vec![
                (THEME, "dark".to_string()),
                (
                    CODEX_AUTH,
                    temp.path().join("auth.json").to_string_lossy().into_owned()
                ),
            ]
        );
    }

    #[test]
    fn the_cli_reference_lists_every_dotenv_setting_and_only_those() {
        let reference = include_str!("../docs/cli.md");
        let mut names: Vec<_> = reference
            .lines()
            .filter_map(|line| line.strip_prefix("| `")?.split_once('`'))
            .map(|(name, _)| name)
            .filter(|name| name.starts_with("ARKO_"))
            .collect();
        names.sort_unstable();
        let mut expected = DOTENV_KEYS;
        expected.sort_unstable();
        assert_eq!(names, expected);
        for name in SECRETS {
            assert!(reference.contains(name), "missing {name}");
        }

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".env");
        let settings: String = names.iter().map(|name| format!("{name}=both\n")).collect();
        std::fs::write(&path, settings).unwrap();
        let read = read_dotenv(&path);
        assert_eq!(
            read.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            expected
        );
        assert!(read.contains(&(TOOLS, "both".to_string())));
    }

    /// Programs that change the ChatGPT logins at once each keep the
    /// others' changes. Each reads the list under the file's lock, writes
    /// it through a temporary file of its own, and leaves none behind.
    #[test]
    fn writers_at_once_keep_each_others_logins() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        // Codex's own login isn't the computer's, whose home may hold one.
        let env = Env::for_folder_in(None, false, Some(&root))
            .with_codex_home(&temp.path().join("codex-home"));
        let files: Vec<PathBuf> = (0..8)
            .map(|writer| {
                let path = temp.path().join(format!("codex-{writer}/auth.json"));
                write_login(&path, &format!("account-{writer}"));
                path
            })
            .collect();
        std::thread::scope(|scope| {
            for file in &files {
                let (root, env) = (&root, &env);
                scope.spawn(move || {
                    for _ in 0..10 {
                        add_chatgpt_login_in(env, root, file).unwrap();
                        remove_chatgpt_login_in(env, root, file).unwrap();
                    }
                    add_chatgpt_login_in(env, root, file).unwrap();
                });
            }
        });
        let mut saved = saved_logins(&root).unwrap();
        saved.sort();
        assert_eq!(saved, files);
        let mut left: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [LOGINS_FILE.to_string(), format!("{LOGINS_FILE}.lock")]
        );
    }

    /// A login another program adds to the list is seen at once, and kept
    /// when this one changes the list after, also once this one chose
    /// some in this run.
    #[test]
    fn a_login_another_program_adds_is_seen_and_kept() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        let [a, b, c] = ["a", "b", "c"].map(|name| {
            let path = temp.path().join(name).join("auth.json");
            write_login(&path, &format!("account-{name}"));
            path
        });
        set_chatgpt_login(&root, &a).unwrap();
        // Another program adds one, as it writes the file.
        std::fs::write(
            root.join(LOGINS_FILE),
            serde_json::json!({ "logins": [&a, &b] }).to_string(),
        )
        .unwrap();
        assert_eq!(login_files(&root), [a.clone(), b.clone()]);
        add_chatgpt_login(&root, &c).unwrap();
        assert_eq!(saved_logins(&root), Some(vec![a, b, c]));
    }

    /// A temporary file left by an earlier process with this one's ID is
    /// passed over, and stays as it was.
    #[test]
    fn a_stale_temporary_file_doesnt_stop_a_save() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        std::fs::create_dir_all(&root).unwrap();
        let stale =
            |count: u64| root.join(format!("{LOGINS_FILE}.{}.{count}.tmp", std::process::id()));
        for count in 0..2000 {
            std::fs::write(stale(count), "stale").unwrap();
        }
        let login = temp.path().join("codex/auth.json");
        write_login(&login, "account-1");
        set_chatgpt_login(&root, &login).unwrap();
        assert_eq!(saved_logins(&root), Some(vec![login]));
        assert_eq!(std::fs::read_to_string(stale(0)).unwrap(), "stale");
    }

    /// A login's path reads back as it was saved, whatever it holds, the
    /// separator of a list of paths too.
    #[test]
    fn a_saved_login_reads_back_unchanged() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        for folder in ["My Files", "it's", "$HOME \"x\" \\ #1", "one:two;three"] {
            let login = temp.path().join(folder).join("auth.json");
            write_login(&login, "account-1");
            set_chatgpt_login(&root, &login).unwrap();
            assert_eq!(saved_logins(&root), Some(vec![login.clone()]), "{folder}");
            assert_eq!(
                chatgpt_logins_in(&root)
                    .into_iter()
                    .filter_map(|login| login.path)
                    .collect::<Vec<_>>(),
                [login]
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(root.join(LOGINS_FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn the_cache_setting_is_read_from_a_dotenv_file() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".env");
        std::fs::write(&path, "ARKO_CACHE_1H=1\n").unwrap();
        assert_eq!(read_dotenv(&path), vec![(CACHE_1H, "1".to_string())]);
    }

    /// No provider's key is read from a `.env` file, and how sessions reach
    /// OpenAI models is.
    #[test]
    fn a_dotenv_file_holds_no_provider_s_key() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(".env");
        std::fs::write(
            &path,
            "OPENAI_API_KEY=sk-proj-1\nGEMINI_API_KEY=AIza1\nGOOGLE_API_KEY=AIza2\nOPENROUTER_API_KEY=sk-or-1\nANTHROPIC_API_KEY=sk-ant-1\nVOYAGE_API_KEY=pa-1\nARKO_OPENAI_AUTH=api-key\n",
        )
        .unwrap();
        assert_eq!(
            read_dotenv(&path),
            vec![(OPENAI_AUTH, "api-key".to_string())]
        );
    }

    /// A key pasted where another provider's goes is caught before it is
    /// saved under the wrong name.
    #[test]
    fn a_key_for_another_provider_is_recognised() {
        let name = |key: Option<&Key>| key.map(|key| key.name);
        assert_eq!(
            name(mistaken_for("sk-ant-api03-x", &OPENAI)),
            Some(ANTHROPIC_KEY)
        );
        assert_eq!(
            name(mistaken_for("sk-or-v1-x", &OPENAI)),
            Some(OPENROUTER_KEY)
        );
        assert_eq!(name(mistaken_for("sk-proj-x", &OPENAI)), None);
        assert_eq!(
            name(mistaken_for("sk-proj-x", &ANTHROPIC)),
            Some(OPENAI_KEY)
        );
        assert_eq!(name(mistaken_for("sk-ant-x", &ANTHROPIC)), None);
        assert_eq!(name(mistaken_for("AIzaSy", &OPENROUTER)), Some(GEMINI_KEY));
        assert_eq!(name(mistaken_for("pa-x", &GEMINI)), Some(VOYAGE_KEY));
        assert_eq!(name(mistaken_for("something", &GEMINI)), None);
        assert_eq!(capitalized(OPENAI.what), "OpenAI API key");
        assert_eq!(capitalized(GEMINI.what), "Gemini API key");
    }

    #[test]
    fn what_is_missing_is_said_where_the_screen_cant_be_shown() {
        let message = Need::GeminiKey {
            model: "gemini-3.1-pro-preview".into(),
        }
        .message();
        assert!(message.contains("needs GEMINI_API_KEY"), "{message}");
        assert!(message.contains("arko --setup"), "{message}");
        let message = Need::ClaudeCode {
            model: "cc:claude-opus-5-5".into(),
            problem: claude_code::Problem::Missing,
        }
        .message();
        assert!(message.contains("no `claude` on the PATH"), "{message}");
        assert!(
            message.contains("npm install -g @anthropic-ai/claude-code"),
            "{message}"
        );
        let message = Need::Any.message();
        for name in [
            ANTHROPIC_KEY,
            OPENAI_KEY,
            GEMINI_KEY,
            OPENROUTER_KEY,
            "Claude Code",
        ] {
            assert!(message.contains(name), "{name}: {message}");
        }
    }

    #[test]
    fn antigravity_setup_says_what_to_do_next() {
        let text = |problem| {
            Need::Antigravity {
                model: "agy:gemini-4-neon".into(),
                problem,
            }
            .message()
        };
        use antigravity::Problem;
        assert_eq!(
            text(Problem::Missing),
            "Install the Antigravity CLI, then run `agy` to sign in."
        );
        assert_eq!(text(Problem::SignedOut), "Run `agy` to sign in.");
        assert_eq!(
            text(Problem::Outdated {
                found: "1.5.13".to_string()
            }),
            "Antigravity CLI 1.5.13 is too old for Arko, which needs 1.5.14. Update it with `agy update`."
        );
        assert_eq!(
            text(Problem::Failed("The CLI didn't answer.".to_string())),
            "Couldn't check Antigravity sign-in. The CLI didn't answer."
        );
    }

    /// A key shows its provider's prefix and its last 4 characters at most.
    #[test]
    fn a_key_shows_masked() {
        assert_eq!(
            masked("sk-ant-api03-0123456789abcdefa1b2", ANTHROPIC.prefix),
            "sk-ant-…a1b2"
        );
        assert_eq!(masked("sk-proj-0123456789wxyz", OPENAI.prefix), "sk-…wxyz");
        assert_eq!(masked("0123456789abcdef", ANTHROPIC.prefix), "…cdef");
        assert_eq!(masked("sk-ant-short", ANTHROPIC.prefix), "sk-ant-…");
        assert_eq!(masked("tiny", OPENAI.prefix), "…");
        assert_eq!(key_named("Google"), Some(&GEMINI));
        assert_eq!(key_named("voyage"), Some(&VOYAGE));
        assert_eq!(key_named("azure"), None);
        assert!(check_pasted("sk-proj-1 2", &OPENAI).is_err());
        assert!(check_pasted("pa-0123", &OPENAI).unwrap_err().starts_with(
            "That looks like a Voyage API key (it starts with pa-), not an OpenAI API key."
        ));
        assert_eq!(check_pasted("sk-proj-0123", &OPENAI), Ok(()));
    }

    /// Removing a setting keeps the file's other lines, and the file stays
    /// readable only by the user.
    /// An Arko folder with a keyring of its own, in memory.
    fn with_keyring(
        store: crate::keyring::Memory,
    ) -> (tempfile::TempDir, PathBuf, Arc<crate::keyring::Memory>) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        std::fs::create_dir_all(&root).unwrap();
        let store = Arc::new(store);
        crate::keyring::use_store(&root, store.clone());
        (temp, root, store)
    }

    /// Whether the test's process sets none of `names`, which would come
    /// first.
    fn unset_here(names: &[&str]) -> bool {
        names.iter().all(|name| std::env::var_os(name).is_none())
    }

    /// A key comes from the keyring, and from no `.env` file, a project's,
    /// the program's, or Arko's own. Other settings still come from those.
    #[test]
    fn a_key_comes_from_the_keyring_and_never_from_a_file() {
        if !unset_here(&[OPENROUTER_KEY, THEME]) {
            return;
        }
        let (temp, root, store) = with_keyring(crate::keyring::Memory::default());
        let project = temp.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        for folder in [&project, &root] {
            std::fs::write(
                folder.join(".env"),
                "OPENROUTER_API_KEY=sk-or-file0123456789\nARKO_THEME=dark\n",
            )
            .unwrap();
        }
        let env = || Env::for_folder_in(Some(&project), false, Some(&root));
        assert_eq!(env().lookup(OPENROUTER_KEY), None);
        assert_eq!(
            env().lookup(THEME),
            Some(("dark".into(), Source::DotEnv(project.join(".env"))))
        );
        crate::keyring::save(&root, OPENROUTER_KEY, "sk-or-keyring0123456789").unwrap();
        assert_eq!(
            env().lookup(OPENROUTER_KEY),
            Some(("sk-or-keyring0123456789".into(), Source::Keyring))
        );
        let state = crate::context::with_env(env(), || key_state(&OPENROUTER));
        assert_eq!(state.source, Some(KeySource::Keyring));
        assert_eq!(state.masked.as_deref(), Some("sk-or-…6789"));
        // A setting that isn't a key is never looked for in the keyring.
        crate::keyring::Store::set(
            store.as_ref(),
            &crate::keyring::account(&root, CACHE_1H),
            "",
            "1",
        )
        .unwrap();
        crate::keyring::load(&root, true);
        assert_eq!(env().lookup(CACHE_1H), None);
    }

    /// The key saved in the keyring comes before the environment's, which
    /// serves where none is saved and is said not to be used where one is.
    /// A Gemini key is read from the environment under its older name
    /// first, and never asked of the keyring under it.
    #[test]
    fn the_keyring_comes_before_the_environment() {
        let set = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(set, _)| *set == name)
                    .map(|(_, value)| value.to_string())
            }
        };
        let none = |_: &str| None;
        let saved = set(&[(ANTHROPIC_KEY, "sk-ant-saved"), (GEMINI_KEY, "AIza-saved")]);
        let environment = set(&[
            (ANTHROPIC_KEY, "sk-ant-environment"),
            (GOOGLE_KEY, "AIza-google"),
            (GEMINI_KEY, "AIza-gemini"),
            (OPENAI_KEY, "sk-environment"),
        ]);
        let in_use = |key: &Key, environment: &dyn Fn(&str) -> Option<String>| {
            in_use_with(key, environment, &|name: &str| {
                assert_ne!(name, GOOGLE_KEY, "never asked of the keyring");
                saved(name)
            })
        };
        assert_eq!(
            in_use(&ANTHROPIC, &environment),
            Some(InUse {
                variable: ANTHROPIC_KEY,
                value: "sk-ant-saved".into(),
                source: KeySource::Keyring,
                unused: Some(ANTHROPIC_KEY),
            })
        );
        assert_eq!(
            in_use(&ANTHROPIC, &none).map(|in_use| in_use.unused),
            Some(None)
        );
        assert_eq!(
            in_use(&OPENAI, &environment),
            Some(InUse {
                variable: OPENAI_KEY,
                value: "sk-environment".into(),
                source: KeySource::Environment,
                unused: None,
            })
        );
        assert_eq!(in_use(&OPENROUTER, &environment), None);
        assert_eq!(
            in_use(&GEMINI, &environment),
            Some(InUse {
                variable: GEMINI_KEY,
                value: "AIza-saved".into(),
                source: KeySource::Keyring,
                unused: Some(GOOGLE_KEY),
            })
        );
        let unsaved = in_use_with(&GEMINI, &environment, &none).unwrap();
        assert_eq!(
            (unsaved.variable, unsaved.value.as_str()),
            (GOOGLE_KEY, "AIza-google")
        );
        // Saving one says the environment's isn't used.
        assert_eq!(
            saved_text(&ANTHROPIC, &environment).note.as_deref(),
            Some("Arko uses this key, not ANTHROPIC_API_KEY in your environment.")
        );
        assert_eq!(saved_text(&OPENROUTER, &environment).note, None);
    }

    /// GOOGLE_API_KEY is never read from the keyring, nor saved there, and
    /// the Gemini key saved is the one in use.
    #[test]
    fn a_gemini_key_is_saved_under_its_own_name_only() {
        if !unset_here(&[GEMINI_KEY, GOOGLE_KEY]) {
            return;
        }
        let (_temp, root, store) = with_keyring(crate::keyring::Memory::default());
        crate::keyring::Store::set(
            store.as_ref(),
            &crate::keyring::account(&root, GOOGLE_KEY),
            "",
            "AIzaGoogle0123456789",
        )
        .unwrap();
        crate::keyring::load(&root, true);
        let gemini = || {
            key_states_in(&root)
                .into_iter()
                .find(|state| state.key == &GEMINI)
                .unwrap()
        };
        assert_eq!(gemini().source, None);
        let env = Env::for_folder_in(None, false, Some(&root));
        assert_eq!(env.lookup(GOOGLE_KEY), None);
        let added = crate::keys::add(
            &root,
            &GEMINI,
            crate::keys::Secret::new("AIzaGemini9876543210"),
        );
        assert!(
            matches!(added, crate::keys::Outcome::Done { .. }),
            "{added:?}"
        );
        assert_eq!(
            (gemini().variable, gemini().masked.as_deref()),
            (GEMINI_KEY, Some("AIza…3210"))
        );
        assert_eq!(
            store
                .entries()
                .get(&crate::keyring::account(&root, GEMINI_KEY))
                .map(String::as_str),
            Some("AIzaGemini9876543210")
        );
    }

    /// An app's read of the keys and the keyring's state calls the keyring
    /// once for each key, and a keyring that stays locked once in all, so
    /// it asks to be unlocked at most once.
    #[test]
    fn one_read_of_the_keys_asks_the_keyring_once() {
        struct Counting(crate::keyring::Memory, std::sync::atomic::AtomicUsize);
        impl crate::keyring::Store for Counting {
            fn get(&self, account: &str) -> Result<Option<String>, crate::keyring::Problem> {
                self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                self.0.get(account)
            }
            fn set(
                &self,
                account: &str,
                label: &str,
                value: &str,
            ) -> Result<(), crate::keyring::Problem> {
                self.0.set(account, label, value)
            }
            fn delete(&self, account: &str) -> Result<(), crate::keyring::Problem> {
                self.0.delete(account)
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        let store = Arc::new(Counting(
            crate::keyring::Memory::failing(crate::keyring::Problem::Failed("it's locked".into())),
            std::sync::atomic::AtomicUsize::new(0),
        ));
        crate::keyring::use_store(&root, store.clone());
        let calls = || store.1.swap(0, std::sync::atomic::Ordering::SeqCst);
        let read = keys_in(&root);
        assert!(read.keyring.is_some_and(|note| !note.unreachable));
        assert_eq!(read.states.len(), KEYS.len());
        assert_eq!(calls(), 1, "one prompt");
        // Unlocked, one call for each key.
        store.0.fail(None);
        let read = keys_in(&root);
        assert_eq!(read.keyring, None);
        assert_eq!(calls(), KEYS.len());
    }

    /// A key added is saved in the keyring, and nowhere else. Removed, it
    /// goes from there, and one from the environment can't be removed.
    #[test]
    fn a_key_added_is_saved_in_the_keyring_only_and_removed_from_there() {
        if !unset_here(&[VOYAGE_KEY]) {
            return;
        }
        let (temp, root, store) = with_keyring(crate::keyring::Memory::default());
        let added = crate::keys::add(
            &root,
            &VOYAGE,
            crate::keys::Secret::new("pa-added0123456789abcd"),
        );
        assert_eq!(
            added,
            crate::keys::Outcome::Done {
                said: format!("Arko saved the Voyage API key in {}.", crate::keyring::NAME),
                warnings: Vec::new()
            }
        );
        assert_eq!(
            store.entries().into_iter().collect::<Vec<_>>(),
            [(
                crate::keyring::account(&root, VOYAGE_KEY),
                "pa-added0123456789abcd".to_string()
            )]
        );
        // No file in the folder or near it holds it.
        let mut folders = vec![temp.path().to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let text = std::fs::read_to_string(&path).unwrap_or_default();
                    assert!(!text.contains("pa-added"), "{}", path.display());
                }
            }
        }
        let removed = crate::keys::remove(&root, &VOYAGE);
        assert_eq!(
            removed,
            crate::keys::Outcome::Done {
                said: format!(
                    "Arko removed the Voyage API key from {}.",
                    crate::keyring::NAME
                ),
                warnings: Vec::new()
            }
        );
        assert!(store.entries().is_empty());
        let removed = crate::keys::remove(&root, &VOYAGE);
        assert_eq!(
            removed,
            crate::keys::Outcome::Failed("No Voyage API key is set.".into())
        );
    }

    /// Where no keyring is reachable, a key added is saved nowhere, and Arko
    /// says to set it in the environment. `/keys` and the setup screen say
    /// so too.
    #[test]
    fn without_a_keyring_nothing_is_saved_and_the_environment_is_the_way() {
        let (temp, root, _store) = with_keyring(crate::keyring::Memory::failing(
            crate::keyring::Problem::Unreachable("no Secret Service".into()),
        ));
        let added = crate::keys::add(
            &root,
            &OPENAI,
            crate::keys::Secret::new("sk-proj-0123456789abcdefwxyz"),
        );
        assert_eq!(
            added,
            crate::keys::Outcome::Failed(
                "No keyring is reachable here, so Arko can't save the key. Set OPENAI_API_KEY in the environment instead".into()
            )
        );
        let files: Vec<_> = std::fs::read_dir(temp.path().join("arko"))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert!(files.is_empty(), "{files:?}");
        let note = keyring_note_in(&root).unwrap();
        assert!(note.unreachable);
        assert_eq!(
            note.text,
            "No keyring is reachable here, so Arko can't save keys. Set them in the environment instead."
        );
    }

    /// A keyring that is there but refuses saves nothing, and says why.
    #[test]
    fn a_keyring_that_refuses_saves_nothing_and_says_why() {
        let (_temp, root, store) = with_keyring(crate::keyring::Memory::failing(
            crate::keyring::Problem::Failed("it's locked".into()),
        ));
        let added = crate::keys::add(
            &root,
            &OPENAI,
            crate::keys::Secret::new("sk-proj-0123456789abcdefwxyz"),
        );
        assert_eq!(
            added,
            crate::keys::Outcome::Failed(format!(
                "Couldn't save the key in {} (it's locked). Unlock it and try again, or set OPENAI_API_KEY in the environment",
                crate::keyring::NAME
            ))
        );
        let note = keyring_note_in(&root).unwrap();
        assert!(!note.unreachable, "{note:?}");
        store.fail(None);
        // As last read, until read again.
        assert!(keyring_note_in(&root).is_some());
        assert!(keys_in(&root).keyring.is_none());
        assert!(keyring_note_in(&root).is_none());
    }

    /// The keys an earlier Arko kept in its .env are named as a session
    /// starts, for the user to add with /keys, and aren't read.
    #[test]
    fn keys_left_in_arkos_env_are_named_and_not_read() {
        let (_temp, root, store) = with_keyring(crate::keyring::Memory::default());
        assert_eq!(old_keys_notice(&root, None), None);
        let dotenv = root.join(".env");
        std::fs::write(
            &dotenv,
            "ARKO_THEME=dark\nexport ANTHROPIC_API_KEY=sk-ant-api03-old0123456789\nGOOGLE_API_KEY=\nVOYAGE_API_KEY='pa-old0123456789'\n",
        )
        .unwrap();
        let notice = |place| {
            old_keys_notice(&root, place)
                .map(|notice| notice.replace(&dotenv.display().to_string(), "FILE"))
        };
        // Where keys are added at the terminal, in an app, and where no
        // keyring is reachable.
        assert_eq!(
            notice(None).as_deref(),
            Some(
                "Arko no longer reads API keys from FILE (ANTHROPIC_API_KEY, VOYAGE_API_KEY). Add them with /keys, then take them out of the file."
            )
        );
        assert_eq!(
            notice(Some("Settings › Models & accounts")).as_deref(),
            Some(
                "Arko no longer reads API keys from FILE (ANTHROPIC_API_KEY, VOYAGE_API_KEY). Add them in Settings › Models & accounts, then take them out of the file."
            )
        );
        store.fail(Some(crate::keyring::Problem::Unreachable(
            "no Secret Service".into(),
        )));
        crate::keyring::load(&root, true);
        assert_eq!(
            notice(Some("Settings › Models & accounts")).as_deref(),
            Some(
                "Arko no longer reads API keys from FILE (ANTHROPIC_API_KEY, VOYAGE_API_KEY). No keyring is reachable here, so set them in the environment, then take them out of the file."
            )
        );
        if unset_here(&[ANTHROPIC_KEY]) {
            let env = Env::for_folder_in(None, false, Some(&root));
            assert_eq!(env.lookup(ANTHROPIC_KEY), None);
        }
    }

    /// The settings' Debug shows which files set what, never a value.
    #[test]
    fn the_settings_debug_never_shows_a_value() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            temp.path().join(".env"),
            "ARKO_CODEX_AUTH=/home/ada/hidden/auth.json\n",
        )
        .unwrap();
        let env = Env::for_folder_in(Some(temp.path()), false, None);
        let shown = format!("{env:?}");
        assert!(shown.contains("ARKO_CODEX_AUTH"), "{shown}");
        assert!(!shown.contains("hidden"), "{shown}");
    }
}
