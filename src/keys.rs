//! Use `/keys` to list, add, replace, or remove API keys during a session.
//! Like the setup screen, `/keys` saves keys in the system keyring. If the
//! keyring is unreachable, Arko saves nothing and asks you to set the key
//! in the environment.
//!
//! The session updates its model client for the agents' next requests and
//! uses the Voyage key for index embeddings. Arko contacts the provider
//! only when an agent or search uses the key. The screen passes the key as
//! a [`Secret`] to keep it out of the input history, transcript, feed, and
//! logs.
//!
//! Even running agents use a replacement key on their next request. If
//! you remove a key without a replacement, agents already using it can
//! keep using it until Arko quits. The session stops offering that
//! provider for new work, including new workers. Removing the Voyage key
//! without a replacement switches searches back to keywords.

use std::sync::{Arc, Mutex};

use arko_ai::{LLMClient, Model, Provider};

use crate::credentials::{self, Key, KeySource, KeyState};
use crate::index;
use crate::providers::{self, OpenAiAuth, OpenAiWay};
use crate::remote::{self, Level, Source};

/// A key value. `Debug` prints `Secret(…)` to keep the value private.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// Returns the value to save and use.
    pub fn reveal(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// How many characters it has.
    pub fn len(&self) -> usize {
        self.0.chars().count()
    }

    pub fn push(&mut self, c: char) {
        self.0.push(c);
    }

    pub fn pop(&mut self) {
        self.0.pop();
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// What adding or removing a key did, for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Saved or removed, with what was done and what to warn about.
    Done { said: String, warnings: Vec<String> },
    /// Another provider's key, or not saved, so nothing changed.
    Failed(String),
}

/// The session's API keys, which the model client and the search indexes
/// use, and the providers the session reaches with them.
pub struct Keys {
    /// These keys, as the changes they announce say ([`share`](Self::share)).
    id: u64,
    /// Arko's folder, whose other sessions hear of the keys added and
    /// removed here, and tell theirs.
    pub(crate) shared: std::sync::OnceLock<std::path::PathBuf>,
    pub(crate) client: Arc<LLMClient>,
    indexes: Option<Arc<index::Indexes>>,
    pub(crate) feed: Option<remote::Feed>,
    /// The session's context, meaning its settings and keys are read and saved as
    /// the session's, whatever thread calls (an app's).
    pub(crate) context: Option<Arc<crate::context::SessionContext>>,
    /// Where the providers are reached, meaning their own addresses, or (tests) a
    /// local server for all of them.
    pub(crate) local: std::sync::OnceLock<String>,
    /// The session's `--codex-auth` file, which comes before ARKO_CODEX_AUTH
    /// ([`use_codex_auth`](Self::use_codex_auth)).
    pub(crate) codex_auth: std::sync::OnceLock<std::path::PathBuf>,
    state: Mutex<State>,
    /// The default route for plain OpenAI names.
    openai: OpenAiWay,
    save_default:
        std::sync::OnceLock<tokio::sync::mpsc::WeakUnboundedSender<crate::engine::Request>>,
    /// The key and options of the OpenRouter client last installed (tests).
    #[cfg(test)]
    installed: Mutex<Option<(String, arko_ai::OpenRouterOptions)>>,
}

struct State {
    /// The providers whose key was removed with no other to take its place.
    /// For OpenAI that is the API key's way, and the ChatGPT login stays.
    withdrawn: Vec<Provider>,
    /// The OpenRouter key added or replaced while Arko runs, which the client
    /// is built again with when the OpenRouter settings change.
    openrouter: Option<String>,
}

/// Adds `key` (or replaces it) with `value` without a session, as an app's
/// accounts page does. It is saved for Arko's folder `root` as the keys menu
/// saves it, and used at once by the sessions open on `root` in this
/// process, and by those that start. It may wait for the keyring, so call it
/// off a UI thread.
pub fn add(root: &std::path::Path, key: &'static Key, value: Secret) -> Outcome {
    let env = credentials::Env::for_folder_in(None, true, Some(root));
    crate::context::with_env(env, || add_in(root, key, value))
}

fn add_in(root: &std::path::Path, key: &'static Key, value: Secret) -> Outcome {
    let value = value.reveal().trim();
    if let Err(problem) = credentials::check_pasted(value, key) {
        return Outcome::Failed(problem);
    }
    let saved = match credentials::save_key(key, value) {
        Ok(saved) => saved,
        Err(error) => return Outcome::Failed(capitalized(&error)),
    };
    log::info!("keys: {} saved", key.name);
    share(root, key, Some(value));
    let mut warnings: Vec<String> = credentials::prefix_note(value, key).into_iter().collect();
    warnings.extend(saved.note);
    Outcome::Done {
        said: format!(
            "Arko saved the {} in {}.",
            without_article(key.what),
            crate::keyring::NAME
        ),
        warnings,
    }
}

/// Removes `key` without a session, when Arko saved the one in use. It goes
/// from the keyring for Arko's folder `root`, and from the sessions open on
/// `root` (each goes by the environment's, if any). It may wait for the
/// keyring, so call it off a UI thread.
pub fn remove(root: &std::path::Path, key: &'static Key) -> Outcome {
    let env = credentials::Env::for_folder_in(None, true, Some(root));
    crate::context::with_env(env, || remove_in(root, key))
}

fn remove_in(root: &std::path::Path, key: &'static Key) -> Outcome {
    let after = match credentials::remove_key(key) {
        Ok(after) => after,
        Err(error) => return Outcome::Failed(capitalized(&error)),
    };
    log::info!("keys: {} removed", key.name);
    share(root, key, None);
    let what = without_article(key.what);
    let from = crate::keyring::NAME;
    Outcome::Done {
        said: match &after.source {
            Some(source) => format!(
                "Arko removed the {what} from {from}, and now uses {}.",
                credentials::source_text(source, after.variable)
            ),
            None => format!("Arko removed the {what} from {from}."),
        },
        warnings: Vec::new(),
    }
}

/// Tells the sessions open on Arko's folder `root` of `key` added (`value`)
/// or removed outside them.
fn share(root: &std::path::Path, key: &'static Key, value: Option<&str>) {
    credentials::announce(credentials::KeyChange {
        root: crate::keyring::identity(root),
        key,
        value: value.map(str::to_string),
        // (No session's keys.)
        origin: 0,
    });
}

impl Keys {
    /// The keys of a session whose model client is `client` (which reaches
    /// OpenAI models the way `openai` says, a way the session's setup may
    /// share) and search indexes `indexes`. `feed` gets a notice of each
    /// change.
    pub fn new(
        client: Arc<LLMClient>,
        openai: impl Into<OpenAiWay>,
        indexes: Option<Arc<index::Indexes>>,
        feed: Option<remote::Feed>,
    ) -> Arc<Self> {
        static IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let openai: OpenAiWay = openai.into();
        // Keep the chosen route even if it lacks credentials.
        if let Some(way) = openai.default_auth() {
            client.set_openai_default_route(way.route());
        }
        Arc::new(Self {
            id: IDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            shared: std::sync::OnceLock::new(),
            client,
            indexes,
            feed,
            context: crate::context::handle(),
            local: std::sync::OnceLock::new(),
            codex_auth: std::sync::OnceLock::new(),
            openai,
            save_default: std::sync::OnceLock::new(),
            state: Mutex::new(State {
                withdrawn: Vec::new(),
                openrouter: None,
            }),
            #[cfg(test)]
            installed: Mutex::new(None),
        })
    }

    /// Shares the keys added and removed with the other sessions open on
    /// Arko's folder `root` in this process, both ways. A key added in one
    /// is used by all of them at once, as if added in each.
    pub fn share(self: &Arc<Self>, root: std::path::PathBuf) {
        if !self.start_sharing(&root) {
            return;
        }
        self.hear_openrouter(&root);
    }

    /// [`share`](Self::share) for a session starting in a task. The OpenRouter
    /// settings, which may wait for a change in progress, are taken on a
    /// thread that can wait. It returns once they are.
    pub(crate) async fn share_async(self: &Arc<Self>, root: std::path::PathBuf) {
        if !self.start_sharing(&root) {
            return;
        }
        let keys = self.clone();
        let _ = tokio::task::spawn_blocking(move || keys.hear_openrouter(&root)).await;
    }

    /// Hears of OpenRouter settings saved from now on, and takes the ones
    /// saved since the client was made (the session starts in between).
    fn hear_openrouter(self: &Arc<Self>, root: &std::path::Path) {
        crate::openrouter::register(root, self);
        self.reconcile_openrouter(root);
    }

    /// Starts sharing the keys and logins on Arko's folder `root`. Returns
    /// false when it was already.
    fn start_sharing(self: &Arc<Self>, root: &std::path::Path) -> bool {
        if self.shared.set(root.to_path_buf()).is_err() {
            return false;
        }
        // (The folder however its path is written.)
        let root = crate::keyring::identity(root);
        self.share_logins(root.clone());
        let mut changes = credentials::changes();
        let keys = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let change = match changes.recv().await {
                    Ok(change) => change,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                let Some(keys) = keys.upgrade() else {
                    break;
                };
                if change.origin == keys.id || change.root != root {
                    continue;
                }
                // Removed, meaning what this session reads next, if anything. (Reading
                // files and settings keys, away from this task.)
                let now = {
                    let keys = keys.clone();
                    let (key, added) = (change.key, change.value.clone());
                    tokio::task::spawn_blocking(move || {
                        let value = added.or_else(|| credentials::key_value(key));
                        keys.apply(key, value.as_deref())
                    })
                    .await
                    .unwrap_or_default()
                };
                let done = if change.value.is_some() {
                    "added"
                } else {
                    "removed"
                };
                keys.notice(&format!(
                    "{} {done} in another session. {now}",
                    capitalized(without_article(change.key.what))
                ));
            }
        });
        true
    }

    /// Tells the other sessions on Arko's folder of a key added or removed
    /// here (see [`share`](Self::share)).
    fn announce(&self, key: &'static Key, value: Option<&str>) {
        if let Some(root) = self.shared.get() {
            credentials::announce(credentials::KeyChange {
                root: crate::keyring::identity(root),
                key,
                value: value.map(str::to_string),
                origin: self.id,
            });
        }
    }

    /// Builds the providers' clients for the server at `url` (tests).
    #[cfg(test)]
    pub fn use_local(&self, url: &str) {
        let _ = self.local.set(url.to_string());
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether the session reaches `provider` for anything that starts now,
    /// OpenAI either way.
    pub fn reaches(&self, provider: &Provider) -> bool {
        if *provider == Provider::OpenAI {
            return self.reaches_openai(OpenAiAuth::ChatGpt)
                || self.reaches_openai(OpenAiAuth::ApiKey);
        }
        self.client.has_provider(provider) && !self.state().withdrawn.contains(provider)
    }

    /// Whether the session reaches OpenAI models `way` for anything that
    /// starts now.
    pub fn reaches_openai(&self, way: OpenAiAuth) -> bool {
        self.client.has_openai_route(way.route())
            && !(way == OpenAiAuth::ApiKey && self.state().withdrawn.contains(&Provider::OpenAI))
    }

    /// Returns the other spelling only when the session can use it.
    pub(crate) fn alternative(&self, model: &Model) -> Option<String> {
        if model.provider != Provider::OpenAI {
            return None;
        }
        let other = match self.openai.of(model)? {
            OpenAiAuth::ChatGpt => OpenAiAuth::ApiKey,
            OpenAiAuth::ApiKey => OpenAiAuth::ChatGpt,
        };
        self.reaches_openai(other).then(|| {
            let name = format!("{}{}", other.prefix(), model.id);
            let billing = match other {
                OpenAiAuth::ChatGpt => "on the ChatGPT plan",
                OpenAiAuth::ApiKey => "billed per token",
            };
            format!("{} ({billing})", providers::short_model_name(&name))
        })
    }

    /// The providers the session reaches, as `remote::Models::reachable`
    /// names them.
    pub fn reachable(&self) -> Vec<String> {
        let provider = |provider| {
            self.reaches(&provider)
                .then(|| providers::provider_key(&provider))
        };
        let openai = |way| self.reaches_openai(way).then(|| way.key());
        [
            provider(Provider::Anthropic),
            openai(OpenAiAuth::ChatGpt),
            openai(OpenAiAuth::ApiKey),
            provider(Provider::Google),
            provider(Provider::OpenRouter),
        ]
        .into_iter()
        .flatten()
        .map(str::to_string)
        .collect()
    }

    /// The way of OpenAI models named without a prefix, when the session has
    /// one.
    pub fn openai_auth(&self) -> Option<OpenAiAuth> {
        self.openai.default_auth()
    }

    pub(crate) fn save_default_through(
        &self,
        requests: tokio::sync::mpsc::WeakUnboundedSender<crate::engine::Request>,
    ) {
        let _ = self.save_default.set(requests);
    }

    /// Takes the first route the client installed, even when both credentials
    /// arrive together. Only the engine writes the session settings.
    pub(crate) fn adopt_openai_default(&self) {
        if let Some(way) = openai_way(&self.client)
            && self.openai.adopt(way)
            && let Some(requests) = self.save_default.get().and_then(|sender| sender.upgrade())
        {
            let _ = requests.send(crate::engine::Request::SaveOpenAiDefault);
        }
    }

    /// What `model` needs that this session doesn't have, which is Claude
    /// Code installed and signed in, or its provider's key (or login). `None`
    /// when it can be used.
    pub fn needs(&self, model: &Model) -> Option<String> {
        match &model.provider {
            Provider::ClaudeCode | Provider::Antigravity => {
                providers::missing_credential(&providers::model_name(model), None)
            }
            Provider::OpenAI => {
                let way = self.openai.of(model);
                (!way.is_some_and(|way| self.reaches_openai(way)))
                    .then(|| providers::openai_credential(way).to_string())
            }
            provider if self.reaches(provider) => None,
            provider => Some(providers::credential_name(provider).to_string()),
        }
    }

    /// Why a new worker can't start on `model`, when it can't. Its
    /// provider's key isn't in this session or was removed while Arko runs,
    /// or Claude Code isn't installed and signed in. The text is written
    /// for the main agent, and says how to go on.
    pub fn refusal(&self, model: &Model) -> Option<String> {
        self.refusal_with(model, &|claude| self.needs(claude))
    }

    /// [`refusal`](Self::refusal) with `claude_code_needs` telling what a
    /// `cc:` model needs that isn't there (`None` when it can run), for the
    /// refusal of a `cc:` model and for the hint to use the user's Claude
    /// plan when an Anthropic key is missing.
    fn refusal_with(
        &self,
        model: &Model,
        claude_code_needs: &dyn Fn(&Model) -> Option<String>,
    ) -> Option<String> {
        const USABLE: &str = "worker_options lists the models usable now.";
        let name = providers::model_name(model);
        if model.provider == Provider::Antigravity {
            return self.needs(model).map(|needs| {
                let hint = providers::needs_text(&name, &needs);
                format!("Can't start a worker. {hint} {USABLE}")
            });
        }
        if model.provider == Provider::ClaudeCode {
            return claude_code_needs(model).map(|needs| {
                if needs == providers::CLAUDE_CODE_SIGNED_IN {
                    format!(
                        "Can't start a worker on {name}. It needs Claude Code signed in. The user signs in with `claude auth login`. {USABLE}"
                    )
                } else if needs == providers::CLAUDE_CODE_UPDATED {
                    format!(
                        "Can't start a worker on {name}. It needs Claude Code updated, since this one has a security flaw. The user updates it with `claude update`. {USABLE}"
                    )
                } else {
                    format!(
                        "Can't start a worker on {name}. It needs {needs}. {USABLE}"
                    )
                }
            });
        }
        let other = "choose a model that worker_options lists as usable now";
        if model.provider == Provider::OpenAI {
            let way = self.openai.of(model);
            if way.is_some_and(|way| self.reaches_openai(way)) {
                return None;
            }
            let key = credentials::OPENAI_KEY;
            let other = self
                .alternative(model)
                .map_or_else(|| other.to_string(), |name| format!("choose {name}"));
            return Some(match way {
                Some(OpenAiAuth::ApiKey) if self.state().withdrawn.contains(&model.provider) => {
                    format!(
                        "Can't start a worker on {name}. The user removed its API key ({key}) while Arko runs. Ask the user to add it back with /keys, or {other}."
                    )
                }
                Some(OpenAiAuth::ApiKey) => format!(
                    "Can't start a worker on {name}. It needs {key}, and this session has none. Ask the user to add it with /keys, or {other}."
                ),
                Some(OpenAiAuth::ChatGpt) => format!(
                    "Can't start a worker on {name}. It needs a ChatGPT login, and this session has none. Ask the user to sign in to Codex with `codex login` and add the login with /chatgpt add, or {other}."
                ),
                None => format!(
                    "Can't start a worker on {name}. It needs a ChatGPT login or {key}, and this session has neither. Ask the user to add {key} with /keys or sign in to Codex with `codex login`, or {other}."
                ),
            });
        }
        if self.reaches(&model.provider) {
            return None;
        }
        let key = match model.provider {
            Provider::Anthropic => credentials::ANTHROPIC_KEY,
            Provider::OpenAI => credentials::OPENAI_KEY,
            Provider::Google => credentials::GEMINI_KEY,
            _ => credentials::OPENROUTER_KEY,
        };
        Some(if self.state().withdrawn.contains(&model.provider) {
            format!(
                "Can't start a worker on {name}. The user removed its API key ({key}) while Arko runs. Ask the user to add it back with /keys, or {other}."
            )
        } else {
            // A Claude model is one word away on the user's Claude plan.
            let plan = (model.provider == Provider::Anthropic)
                .then(|| {
                    format!(
                        "{}{}",
                        providers::CLAUDE_CODE,
                        providers::short_model_name(&name)
                    )
                })
                .filter(|cc| {
                    providers::resolve_model(cc)
                        .is_ok_and(|claude| claude_code_needs(&claude).is_none())
                })
                .map(|cc| format!(", start it as {cc} on the user's Claude plan"))
                .unwrap_or_default();
            format!(
                "Can't start a worker on {name}. It needs {key}, and this session has none. Ask the user to add it with /keys{plan}, or {other}."
            )
        })
    }

    /// Saves or replaces `key` in the keyring and applies `value` to the
    /// session. Returns `Outcome::Failed` if the keyring is unavailable.
    pub fn add(&self, key: &'static Key, value: Secret) -> Outcome {
        crate::context::within(self.context.clone(), || self.add_here(key, value))
    }

    fn add_here(&self, key: &'static Key, value: Secret) -> Outcome {
        let value = value.reveal().trim();
        if let Err(problem) = credentials::check_pasted(value, key) {
            return Outcome::Failed(problem);
        }
        let saved = match credentials::save_key(key, value) {
            Ok(saved) => saved,
            Err(error) => return Outcome::Failed(capitalized(&error)),
        };
        log::info!("keys: {} saved and used", key.name);
        let now = self.apply(key, Some(value));
        self.announce(key, Some(value));
        let said = format!(
            "Arko saved the {} in {}. {now}",
            without_article(key.what),
            crate::keyring::NAME
        );
        let mut warnings: Vec<String> = credentials::prefix_note(value, key).into_iter().collect();
        warnings.extend(saved.note);
        self.notice(&format!(
            "{} added. {now}",
            capitalized(without_article(key.what))
        ));
        Outcome::Done { said, warnings }
    }

    /// Removes `key` from the keyring if Arko saved the key in use. If the
    /// environment supplies a replacement, Arko uses it for new work.
    pub fn remove(&self, key: &'static Key) -> Outcome {
        crate::context::within(self.context.clone(), || self.remove_here(key))
    }

    fn remove_here(&self, key: &'static Key) -> Outcome {
        let after = match credentials::remove_key(key) {
            Ok(after) => after,
            Err(error) => return Outcome::Failed(capitalized(&error)),
        };
        log::info!("keys: {} removed", key.name);
        let value = credentials::key_value(key);
        let now = self.apply(key, value.as_deref());
        self.announce(key, None);
        let what = without_article(key.what);
        let from = crate::keyring::NAME;
        let said = match (&after.source, value.is_some()) {
            (Some(source), true) => format!(
                "Arko removed the {what} from {from}, and now uses {}.",
                credentials::source_text(source, after.variable)
            ),
            _ => format!("Arko removed the {what} from {from}. {now}"),
        };
        self.notice(&format!(
            "{} removed.",
            capitalized(without_article(key.what))
        ));
        Outcome::Done {
            said,
            warnings: Vec::new(),
        }
    }

    /// Uses `value` as `key` from now on (none means the key was removed, and
    /// none takes its place). Returns what that means, as a sentence.
    pub(crate) fn apply(&self, key: &Key, value: Option<&str>) -> String {
        let provider = match key.name {
            credentials::ANTHROPIC_KEY => Provider::Anthropic,
            credentials::OPENAI_KEY => Provider::OpenAI,
            credentials::GEMINI_KEY => Provider::Google,
            credentials::OPENROUTER_KEY => Provider::OpenRouter,
            _ => {
                if let Some(indexes) = &self.indexes {
                    indexes.set_voyage_key(value.map(str::to_string));
                }
                return match (value, &self.indexes) {
                    (Some(_), Some(_)) => "The search indexes use it now.",
                    // (This session's indexes couldn't be opened.)
                    (Some(_), None) => "New sessions use it for the search indexes.",
                    (None, _) => "Searches started from now on match keywords only.",
                }
                .to_string();
            }
        };
        // For OpenRouter, the key and the settings installed are the latest
        // of both. A change to the settings waits while this runs. (The
        // lock of the settings comes before the state's.)
        let _settings = (provider == Provider::OpenRouter)
            .then(|| {
                self.shared
                    .get()
                    .map(|root| crate::openrouter::lock_root(root))
            })
            .flatten();
        if provider == Provider::OpenAI
            && let Some(value) = value
        {
            self.client.set_openai_route_client(self.local_url(
                arko_ai::providers::openai::OpenAIClient::new(value),
                arko_ai::providers::openai::OpenAIClient::with_base_url,
            ));
            self.state()
                .withdrawn
                .retain(|withdrawn| *withdrawn != provider);
            self.adopt_openai_default();
            return if self.openai_auth() == Some(OpenAiAuth::ApiKey) {
                "OpenAI models can use it now."
            } else {
                "Models named with openai: can use it now."
            }
            .to_string();
        }
        let reached = match provider {
            Provider::OpenAI => self.client.has_openai_route(arko_ai::OpenAIRoute::ApiKey),
            _ => self.client.has_provider(&provider),
        };
        let mut state = self.state();
        let Some(value) = value else {
            if provider == Provider::OpenRouter {
                state.openrouter = None;
            }
            if reached && !state.withdrawn.contains(&provider) {
                state.withdrawn.push(provider);
            }
            return "Agents already using it keep it until Arko quits.".to_string();
        };
        match provider {
            Provider::Anthropic => self.client.set_anthropic_client(self.local_url(
                arko_ai::providers::anthropic::AnthropicClient::new(value),
                arko_ai::providers::anthropic::AnthropicClient::with_base_url,
            )),
            Provider::Google => self.client.set_google_client(self.local_url(
                arko_ai::providers::google::GoogleClient::new(value),
                arko_ai::providers::google::GoogleClient::with_base_url,
            )),
            _ => {
                state.openrouter = Some(value.to_string());
                // A file that can't be read leaves the client as it is, with the
                // key and settings it has, else none. The settings may hold
                // restrictions, so a client without them isn't installed.
                match self.openrouter_settings() {
                    Ok(settings) => self.install_openrouter(value, &settings),
                    Err(error) => {
                        return if self.client.has_provider(&provider)
                            && !state.withdrawn.contains(&provider)
                        {
                            format!(
                                "{error}, so this session keeps the key and the settings it has until a change to them."
                            )
                        } else {
                            format!(
                                "{error}, so OpenRouter's models can't be used until it is fixed."
                            )
                        };
                    }
                }
            }
        }
        state.withdrawn.retain(|withdrawn| *withdrawn != provider);
        format!("{} can be used now.", models_of(&provider))
    }

    /// `client`, on the local server when there is one (tests).
    fn local_url<T>(&self, client: T, with_base_url: impl FnOnce(T, String) -> T) -> T {
        match self.local.get() {
            Some(url) => with_base_url(client, url.clone()),
            None => client,
        }
    }

    /// The OpenRouter settings of Arko's folder, as the file has them now, or
    /// why it can't be read.
    fn openrouter_settings(&self) -> Result<crate::openrouter::Settings, String> {
        match self.shared.get() {
            Some(root) => crate::openrouter::Settings::read_to_use(root),
            None => Ok(crate::openrouter::Settings::default()),
        }
    }

    /// Has the model client reach OpenRouter with `key` and `settings`, for
    /// the requests from now on (the local server, in tests).
    fn install_openrouter(&self, key: &str, settings: &crate::openrouter::Settings) {
        self.client
            .set_openrouter_client(crate::openrouter::client_with(
                key,
                settings,
                self.local.get().map(String::as_str),
            ));
        #[cfg(test)]
        {
            *crate::lock(&self.installed) = Some((key.to_string(), settings.options()));
        }
    }

    /// The key and options of the OpenRouter client last installed (tests).
    #[cfg(test)]
    pub(crate) fn installed(&self) -> Option<(String, arko_ai::OpenRouterOptions)> {
        crate::lock(&self.installed).clone()
    }

    /// Remembers the OpenRouter key the client started with, which the
    /// client is made again with when the settings change.
    pub(crate) fn use_openrouter_key(&self, key: &str) {
        self.state().openrouter = Some(key.to_string());
    }

    /// Installs the OpenRouter client again with `settings`, from the key in
    /// use, and says so unless `quiet`. It runs under the settings' lock, as
    /// a change is made, or as a key is replaced, so it never goes by a
    /// key or settings that something newer has replaced.
    pub(crate) fn use_openrouter_settings(
        &self,
        settings: &crate::openrouter::Settings,
        announce: bool,
    ) {
        // A key added after one was removed waits here too, for settings that
        // can be read (removing clears the key kept, so one that is there
        // was added since).
        let kept = self.state().openrouter.clone();
        let reaches = self.reaches(&Provider::OpenRouter);
        let key = match (kept, reaches) {
            (Some(key), _) => Some(key),
            (None, true) => crate::context::within(self.context.clone(), || {
                credentials::key_value(&credentials::OPENROUTER)
            }),
            (None, false) => None,
        };
        let Some(key) = key else {
            return;
        };
        self.install_openrouter(&key, settings);
        self.state()
            .withdrawn
            .retain(|withdrawn| *withdrawn != Provider::OpenRouter);
        if announce {
            self.notice(
                "OpenRouter settings changed. This session uses them from its next request.",
            );
        }
    }

    /// Takes the OpenRouter settings as the file has them now, once this
    /// session hears of changes, for the ones saved while it started. A file
    /// that can't be read leaves the client as it is.
    fn reconcile_openrouter(&self, root: &std::path::Path) {
        let _settings = crate::openrouter::lock_root(root);
        if !self.reaches(&Provider::OpenRouter) {
            return;
        }
        match crate::openrouter::Settings::read_to_use(root) {
            Ok(settings) => self.use_openrouter_settings(&settings, false),
            Err(error) => self.notice(&format!(
                "{error} This session keeps the OpenRouter settings it has."
            )),
        }
    }

    /// This session's number, which its own changes are announced under.
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn notice(&self, text: &str) {
        if let Some(feed) = &self.feed {
            feed.notice(Level::Info, text);
        }
    }
}

/// Returns the client's default even if the route lacks credentials.
pub fn openai_way(client: &LLMClient) -> Option<OpenAiAuth> {
    client.openai_default_route().map(OpenAiAuth::from)
}

/// A provider's models, as a sentence names them.
fn models_of(provider: &Provider) -> &'static str {
    match provider {
        Provider::Anthropic => "Claude models on the Anthropic API",
        Provider::OpenAI => "OpenAI models",
        Provider::Google => "Gemini models",
        _ => "OpenRouter's models",
    }
}

/// "OpenAI API key" with a capital, as a sentence starts.
fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// "an OpenAI API key" without its article.
fn without_article(what: &str) -> &str {
    what.split_once(' ').map_or(what, |(_, rest)| rest)
}

/// `/keys` as the line prompt and the web page show it, meaning each key, masked
/// (`values`, at the terminal only), and where it comes from or what it is
/// for.
pub fn list(states: &[KeyState], values: bool) -> Vec<String> {
    let mut lines = vec!["API keys".to_string()];
    for state in states {
        let shown = match (&state.masked, values) {
            (None, _) => "not set".to_string(),
            (Some(masked), true) => masked.clone(),
            (Some(_), false) => "set".to_string(),
        };
        let about = match &state.source {
            None => state.key.purpose.to_string(),
            Some(KeySource::Keyring) => match state.unused {
                Some(unused) => format!(
                    "saved in {} ({unused} in Arko's environment isn't used)",
                    crate::keyring::NAME
                ),
                None => format!("saved in {}", crate::keyring::NAME),
            },
            Some(source) => format!("from {}", credentials::source_text(source, state.variable)),
        };
        lines.push(format!("  {:<15}{shown:<16}{about}", state.key.provider));
    }
    lines
}

/// How `/keys` is used.
pub const USAGE: &str = "/keys lists the API keys. /keys add PROVIDER adds or replaces one, and /keys remove PROVIDER removes one Arko saved. The providers are anthropic, openai, gemini, openrouter and voyage.";

/// The key `/keys add PROVIDER` (a whole line) adds, which the line prompt
/// reads with the input hidden.
#[cfg(feature = "tui")]
pub fn added_at_prompt(line: &str) -> Option<&'static Key> {
    match line.split_whitespace().collect::<Vec<_>>().as_slice() {
        ["/keys", "add", provider] => credentials::key_named(provider),
        _ => None,
    }
}

/// Reads `key` at the line prompt with echo off, saves it, and reports
/// how Arko will use it. Run `/keys add` on the input thread so the prompt
/// has exclusive use of the terminal.
#[cfg(feature = "tui")]
pub fn add_at_prompt(keys: &Keys, key: &'static Key) {
    let out = crate::ui::Output::new(None, false);
    if let Some(note) = credentials::keyring_note().filter(|note| note.unreachable) {
        return out.line(&out.warn(&note.text));
    }
    let value = match credentials::read_key(&out, key) {
        Ok(Some(value)) => value,
        Ok(None) => return out.line(&out.dim("No key was added.")),
        Err(error) => return out.line(&out.error(&crate::ui::sentence(&error))),
    };
    // Its start and last 4 characters, so the key pasted is the one meant.
    out.line(&out.dim(&format!(
        "{} {}",
        capitalized(without_article(key.what)),
        credentials::masked(&value, key.prefix)
    )));
    match keys.add(key, Secret::new(value)) {
        Outcome::Done { said, warnings } => {
            out.line(&said);
            for warning in warnings {
                out.line(&out.warn(&warning));
            }
        }
        Outcome::Failed(why) => out.line(&out.error(&why)),
    }
}

impl crate::Harness {
    /// `/keys`, typed at the line prompt or sent from the page, lists the
    /// API keys (masked at the terminal, and only whether each is set on the
    /// page), and removes one Arko saved. Adding one takes hidden input,
    /// which the full-screen view and the line prompt read themselves.
    pub(crate) fn keys_command(&mut self, argument: &str, source: Source) {
        let words: Vec<&str> = argument.split_whitespace().collect();
        let key = |word: &str| {
            credentials::key_named(word)
                .ok_or_else(|| format!("Arko takes no API key for `{word}`. {USAGE}"))
        };
        let result = match words.as_slice() {
            [] => {
                let states = credentials::key_states();
                let note = credentials::keyring_note().map(|note| note.text);
                if source == Source::Terminal {
                    // The values, masked, at the line prompt only.
                    for line in list(&states, true) {
                        self.output.echo(&line);
                    }
                    if let Some(note) = &note {
                        self.output.echo(note);
                    }
                    self.output.echo(&self.output.dim(USAGE));
                    let shown = list(&states, false).into_iter().chain(note).collect::<Vec<_>>();
                    self.feed.output(&shown.join("\n"));
                } else {
                    self.mirrored(|harness| {
                        for line in list(&states, false).into_iter().chain(note) {
                            harness.output.line(&line);
                        }
                        harness
                            .output
                            .line("Add or remove keys at the terminal. This page isn't encrypted.");
                    });
                }
                return;
            }
            ["add" | "remove", ..] if source == Source::Web => Err(
                "API keys are added and removed at the terminal."
                    .to_string(),
            ),
            ["add", word] => key(word).and_then(|_| {
                Err("/keys add reads the key with the input hidden, which needs a terminal. Set it in the environment instead.".to_string())
            }),
            ["remove", word] => key(word).map(|key| self.keys.remove(key)),
            _ => Err(USAGE.to_string()),
        };
        self.mirrored(|harness| match result {
            Ok(Outcome::Done { said, warnings }) => {
                harness.output.line(&said);
                for warning in warnings {
                    harness.output.line(&harness.output.warn(&warning));
                }
            }
            Ok(Outcome::Failed(why)) | Err(why) => harness.output.line(&harness.output.error(&why)),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A key added without a session (an app's accounts) is used at once by
    /// the sessions open on that Arko folder.
    #[tokio::test]
    async fn a_key_added_without_a_session_reaches_open_sessions() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        let feed = remote::Feed::new("main");
        let keys = Keys::new(Arc::new(LLMClient::new()), None, None, Some(feed));
        keys.share(root.clone());
        // As `add` does once the key is saved.
        share(&root, &credentials::OPENROUTER, Some("sk-or-test"));
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !keys.reaches(&Provider::OpenRouter) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    /// A model whose provider the session doesn't reach, or whose key was
    /// removed, is refused with what it needs and how to go on. One it
    /// reaches isn't refused.
    #[test]
    fn a_worker_is_refused_on_a_provider_the_session_does_not_reach() {
        let client = LLMClient::new()
            .with_openai_client(arko_ai::providers::openai::OpenAIClient::new("test-key"));
        let keys = Keys::new(Arc::new(client), Some(OpenAiAuth::ApiKey), None, None);
        let model = |name: &str| providers::resolve_model(name).unwrap();
        assert_eq!(keys.refusal(&model("sol")), None);
        assert_eq!(
            keys.refusal_with(&model("opus"), &|_| Some("Claude Code installed".into()))
                .unwrap(),
            "Can't start a worker on claude-opus-5-5. It needs ANTHROPIC_API_KEY, and this session has none. Ask the user to add it with /keys, or choose a model that worker_options lists as usable now."
        );
        // A Claude Code model says what Claude Code needs, and a ready one
        // isn't refused.
        let cc = model("cc:opus");
        assert_eq!(keys.refusal_with(&cc, &|_| None), None);
        assert_eq!(
            keys.refusal_with(&cc, &|_| Some("Claude Code signed in".into()))
                .unwrap(),
            "Can't start a worker on cc:claude-opus-5-5. It needs Claude Code signed in. The user signs in with `claude auth login`. worker_options lists the models usable now."
        );
        assert_eq!(
            keys.refusal_with(&cc, &|_| Some("Claude Code installed".into()))
                .unwrap(),
            "Can't start a worker on cc:claude-opus-5-5. It needs Claude Code installed. worker_options lists the models usable now."
        );
        // A ChatGPT login is not added with /keys.
        let none = Keys::new(Arc::new(LLMClient::new()), None, None, None);
        assert_eq!(
            none.refusal(&model("sol")).unwrap(),
            "Can't start a worker on gpt-6.2-sol. It needs a ChatGPT login or OPENAI_API_KEY, and this session has neither. Ask the user to add OPENAI_API_KEY with /keys or sign in to Codex with `codex login`, or choose a model that worker_options lists as usable now."
        );
        // With Claude Code ready, the Claude plan is the next step.
        assert_eq!(
            keys.refusal_with(&model("opus"), &|_| None).unwrap(),
            "Can't start a worker on claude-opus-5-5. It needs ANTHROPIC_API_KEY, and this session has none. Ask the user to add it with /keys, start it as cc:opus on the user's Claude plan, or choose a model that worker_options lists as usable now."
        );

        assert!(
            keys.refusal(&model("gemini"))
                .unwrap()
                .contains("It needs GEMINI_API_KEY")
        );
        assert!(
            keys.refusal(&model("openrouter:anthropic/claude-opus-5.5"))
                .unwrap()
                .contains("Can't start a worker on openrouter:anthropic/claude-opus-5.5. It needs OPENROUTER_API_KEY")
        );
        // A key removed while Arko runs says so.
        keys.apply(&credentials::OPENAI, None);
        assert_eq!(
            keys.refusal(&model("sol")).unwrap(),
            "Can't start a worker on gpt-6.2-sol. The user removed its API key (OPENAI_API_KEY) while Arko runs. Ask the user to add it back with /keys, or choose a model that worker_options lists as usable now."
        );
    }

    /// An OpenAI key added to a session on the ChatGPT login is set beside
    /// the login, which OpenAI models named without a prefix keep, also when
    /// the session has no login. Removed, only the key's way stops for new
    /// work, and a session on the key with a login beside it doesn't move
    /// its models to the login.
    #[test]
    fn an_openai_key_is_set_beside_the_login_and_removed_alone() {
        use arko_ai::OpenAIRoute;
        use arko_ai::providers::openai::OpenAIClient;
        let sol = providers::resolve_model("sol").unwrap();
        let login = || OpenAIClient::new_chatgpt_oauth("token", None, "account");
        let client = Arc::new(LLMClient::new().with_openai_client(login()));
        let keys = Keys::new(client.clone(), Some(OpenAiAuth::ChatGpt), None, None);
        assert!(!keys.reaches_openai(OpenAiAuth::ApiKey));
        assert_eq!(
            keys.apply(&credentials::OPENAI, Some("sk-proj-test")),
            "Models named with openai: can use it now."
        );
        assert!(client.has_openai_route(OpenAIRoute::ApiKey));
        assert_eq!(client.openai_default_route(), Some(OpenAIRoute::ChatGpt));
        assert_eq!(keys.openai_auth(), Some(OpenAiAuth::ChatGpt));
        assert!(keys.reaches_openai(OpenAiAuth::ApiKey));
        assert_eq!(keys.needs(&sol), None);
        assert_eq!(
            keys.apply(&credentials::OPENAI, None),
            "Agents already using it keep it until Arko quits."
        );
        assert!(!keys.reaches_openai(OpenAiAuth::ApiKey));
        assert!(keys.reaches_openai(OpenAiAuth::ChatGpt));
        assert_eq!(keys.needs(&sol), None);
        assert_eq!(keys.refusal(&sol), None);

        // A session on the ChatGPT login that has none keeps its way when a
        // key is added, so its OpenAI models are never billed per token unasked.
        let neither = Arc::new(LLMClient::new());
        let keys = Keys::new(neither.clone(), Some(OpenAiAuth::ChatGpt), None, None);
        assert_eq!(keys.needs(&sol).as_deref(), Some("a ChatGPT login"));
        keys.apply(&credentials::OPENAI, Some("sk-proj-test"));
        assert!(neither.has_openai_route(OpenAIRoute::ApiKey));
        assert_eq!(keys.openai_auth(), Some(OpenAiAuth::ChatGpt));
        assert_eq!(keys.needs(&sol).as_deref(), Some("a ChatGPT login"));
        assert!(
            keys.refusal(&sol)
                .unwrap()
                .contains("It needs a ChatGPT login")
        );

        // On the key with a login beside it, the key removed leaves the
        // session's OpenAI models without their way.
        let both = Arc::new(
            LLMClient::new()
                .with_openai_client(login())
                .with_openai_client(OpenAIClient::new("sk-proj-test")),
        );
        let keys = Keys::new(both.clone(), Some(OpenAiAuth::ApiKey), None, None);
        keys.apply(&credentials::OPENAI, None);
        assert_eq!(keys.needs(&sol).as_deref(), Some("OPENAI_API_KEY"));
        assert!(
            keys.refusal(&sol)
                .unwrap()
                .contains("The user removed its API key (OPENAI_API_KEY) while Arko runs.")
        );
        assert!(keys.reaches_openai(OpenAiAuth::ChatGpt));
    }

    /// A worker that starts workers has no `worker_options`, so a refusal
    /// sends it to its lead and not to the tool, whichever the cause.
    #[test]
    fn a_refusal_a_worker_reads_does_not_name_worker_options() {
        let client = LLMClient::new()
            .with_openai_client(arko_ai::providers::openai::OpenAIClient::new("test-key"));
        let keys = Keys::new(Arc::new(client), Some(OpenAiAuth::ApiKey), None, None);
        let none = Keys::new(Arc::new(LLMClient::new()), None, None, None);
        let model = |name: &str| providers::resolve_model(name).unwrap();
        let cc = model("cc:opus");
        let mut refusals = vec![
            keys.refusal_with(&model("opus"), &|_| None).unwrap(),
            keys.refusal_with(&model("opus"), &|_| Some("Claude Code installed".into()))
                .unwrap(),
            keys.refusal_with(&cc, &|_| Some("Claude Code signed in".into()))
                .unwrap(),
            keys.refusal_with(&cc, &|_| Some("Claude Code installed".into()))
                .unwrap(),
            none.refusal(&model("sol")).unwrap(),
        ];
        keys.apply(&credentials::OPENAI, None);
        refusals.push(keys.refusal(&model("sol")).unwrap());
        for refusal in refusals {
            assert!(refusal.contains("worker_options"), "{refusal}");
            let read = crate::chooser::for_a_worker(&refusal);
            assert!(!read.contains("worker_options"), "{read}");
            assert!(read.contains("your lead"), "{read}");
            // (A worker can't ask the user. Its lead can.)
            assert!(!read.contains("Ask the user"), "{read}");
        }
    }

    /// A key added in one session is used at once by the others open on the
    /// same Arko folder (not by those on another), and they say so. The one
    /// that added it has it already.
    #[tokio::test]
    async fn a_key_added_reaches_every_open_session() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        let session = |feed: &remote::Feed| {
            Keys::new(Arc::new(LLMClient::new()), None, None, Some(feed.clone()))
        };
        let (feed_a, feed_b, feed_c) = (
            remote::Feed::new("main"),
            remote::Feed::new("main"),
            remote::Feed::new("main"),
        );
        let (a, b, elsewhere) = (session(&feed_a), session(&feed_b), session(&feed_c));
        a.share(root.clone());
        b.share(root.clone());
        elsewhere.share(temp.path().join("other"));
        // As `add` does once the key is saved and used.
        a.announce(&credentials::OPENROUTER, Some("sk-or-test"));
        let notices = |feed: &remote::Feed| {
            feed.subscribe()
                .0
                .items
                .into_iter()
                .map(|item| item.text)
                .collect::<Vec<_>>()
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !(b.reaches(&Provider::OpenRouter) && !notices(&feed_b).is_empty()) {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            notices(&feed_b)
                .iter()
                .any(|text| text.starts_with("OpenRouter API key added in another session.")),
            "{:?}",
            notices(&feed_b)
        );
        assert!(!a.reaches(&Provider::OpenRouter), "its own change");
        assert!(
            !elsewhere.reaches(&Provider::OpenRouter),
            "another Arko folder"
        );
        assert!(notices(&feed_c).is_empty());
    }

    /// An app's accounts save keys in the keyring for the Arko folder they
    /// are given, and the ChatGPT login in that folder, and touch no other.
    #[test]
    fn accounts_save_in_the_arko_folder_they_are_given() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        std::fs::create_dir_all(&root).unwrap();
        let keyring = Arc::new(crate::keyring::Memory::default());
        crate::keyring::use_store(&root, keyring.clone());
        let in_keyring = || {
            keyring
                .entries()
                .get(&crate::keyring::account(&root, credentials::OPENROUTER_KEY))
                .cloned()
        };
        // (The user's own Arko folder is only looked at, never read.)
        let own = credentials::Env::for_folder(None, false).arko_dotenv().ok();
        let stamp = || {
            own.as_ref()
                .and_then(|path| std::fs::metadata(path).ok())
                .map(|meta| (meta.len(), meta.modified().ok()))
        };
        let before = stamp();
        let saved = || std::fs::read_to_string(root.join(".env")).unwrap_or_default();
        let key: &'static Key = credentials::KEYS
            .into_iter()
            .find(|key| key.name == credentials::OPENROUTER_KEY)
            .unwrap();
        let outcome = add(
            &root,
            key,
            Secret::new("sk-or-v1-0123456789abcdef0123456789abcdef"),
        );
        let Outcome::Done { said, .. } = &outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(
            said,
            &format!(
                "Arko saved the OpenRouter API key in {}.",
                crate::keyring::NAME
            )
        );
        assert_eq!(
            in_keyring().as_deref(),
            Some("sk-or-v1-0123456789abcdef0123456789abcdef")
        );
        assert!(!saved().contains("OPENROUTER_API_KEY="));
        if std::env::var_os(credentials::OPENROUTER_KEY).is_none() {
            let outcome = remove(&root, key);
            assert_eq!(
                outcome,
                Outcome::Done {
                    said: format!(
                        "Arko removed the OpenRouter API key from {}.",
                        crate::keyring::NAME
                    ),
                    warnings: Vec::new()
                }
            );
            assert_eq!(in_keyring(), None);
        }
        let auth = temp.path().join("auth.json");
        std::fs::write(
            &auth,
            r#"{"tokens": {"access_token": "access-1", "account_id": "account-1"}}"#,
        )
        .unwrap();
        let login = credentials::set_chatgpt_login(&root, &auth).unwrap();
        assert_eq!(login.path.as_deref(), Some(auth.as_path()));
        let logins =
            || std::fs::read_to_string(root.join(credentials::LOGINS_FILE)).unwrap_or_default();
        assert!(logins().contains("auth.json"), "{}", logins());
        assert!(!saved().contains("ARKO_CODEX_AUTH="));
        assert_eq!(
            credentials::chatgpt_login_in(&root).path.as_deref(),
            Some(auth.as_path())
        );
        // Back to Codex's own login, unless the environment names one.
        if std::env::var_os(credentials::CODEX_AUTH).is_none() {
            let login = credentials::clear_chatgpt_login(&root).unwrap();
            assert_eq!(login.source, credentials::LoginSource::Default);
            assert!(logins().is_empty());
            assert_eq!(
                credentials::chatgpt_login_in(&root).source,
                credentials::LoginSource::Default
            );
        }
        // The keys of this Arko folder, read without changing what the
        // process reads.
        crate::keyring::save(&root, credentials::VOYAGE_KEY, "pa-0123456789abcdef0123").unwrap();
        if std::env::var_os(credentials::VOYAGE_KEY).is_none() {
            let voyage = credentials::key_states_in(&root)
                .into_iter()
                .find(|state| state.variable == credentials::VOYAGE_KEY)
                .unwrap();
            assert_eq!(voyage.source, Some(KeySource::Keyring));
            assert_ne!(
                credentials::current().arko_dotenv().ok(),
                Some(root.join(".env"))
            );
        }
        assert_eq!(stamp(), before, "the user's own .env is untouched");
    }

    #[test]
    fn a_secret_is_never_shown() {
        let secret = Secret::new("sk-ant-api03-secret");
        assert_eq!(format!("{secret:?}"), "Secret(…)");
        assert_eq!(secret.len(), 19);
    }

    #[test]
    fn the_list_shows_values_at_the_terminal_only() {
        let states = vec![
            KeyState {
                key: &credentials::ANTHROPIC,
                masked: Some("sk-ant-…a1b2".into()),
                variable: credentials::ANTHROPIC_KEY,
                source: Some(KeySource::Keyring),
                unused: None,
            },
            KeyState {
                key: &credentials::GEMINI,
                masked: Some("AIza…x9Yz".into()),
                variable: credentials::GOOGLE_KEY,
                source: Some(KeySource::Environment),
                unused: None,
            },
            KeyState {
                key: &credentials::VOYAGE,
                masked: None,
                variable: credentials::VOYAGE_KEY,
                source: None,
                unused: None,
            },
        ];
        let at_terminal = list(&states, true).join("\n");
        assert_eq!(
            at_terminal,
            format!(
                "API keys
  Anthropic      sk-ant-…a1b2    saved in {}
  Google         AIza…x9Yz       from GOOGLE_API_KEY in Arko's environment
  Voyage         not set         The search indexes embed with it, to search by meaning.",
                crate::keyring::NAME
            )
        );
        let on_the_page = list(&states, false).join("\n");
        assert!(!on_the_page.contains("a1b2") && !on_the_page.contains("x9Yz"));
        assert!(on_the_page.contains(&format!(
            "Anthropic      set             saved in {}",
            crate::keyring::NAME
        )));
        // A key saved, and one in the environment too, which isn't used.
        let mut both = states[0].clone();
        both.unused = Some(credentials::ANTHROPIC_KEY);
        assert_eq!(
            list(&[both], true)[1],
            format!(
                "  Anthropic      sk-ant-…a1b2    saved in {} (ANTHROPIC_API_KEY in Arko's environment isn't used)",
                crate::keyring::NAME
            )
        );
    }
}
