//! The handover sizes of the main agent and of the workers, which the user
//! changes while the session runs (`/handover-at`), and the handovers Arko
//! asks the main agent for at once (`/handover`).
//!
//! An agent's configuration holds the size it hands over at, and it is
//! saved with the session. A resumed conversation keeps it, and its prompt
//! cache with it. So the size the user sets goes to the framework instead,
//! as the main agent's `HandoverThreshold` and the workers' one, which the
//! workflow gives each run of the agent (`WorkflowBuilder::
//! agent_handover_threshold`). The runtime hands over at it in place of the
//! configured size, larger or smaller, from its next check on, meaning a worker
//! running too, and one started, continued, or resumed later. Each worker
//! goes by its own size, its model's, the workers', or its configured size,
//! in that order. `with_each` supplies the worker and model sizes and
//! `with_most` caps the result at the model's room. The session saves the
//! sizes and applies them again on resume. At the size,
//! the agent writes its report and goes on from it in a fresh
//! conversation. An agent in Claude Code compacts instead (see
//! `agents::compacts`). Claude Code's `/compact` summarises the
//! conversation, and the agent goes on from the summary in the same
//! conversation. For `/handover`, Arko asks with
//! `UserCommand::RequestHandover`, through the command channel of the run,
//! which it reaches through the tools the run is bound to
//! (`Tool::bind_runtime`). The shell tool keeps them in [`Runs`].

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use arko_agents::runtime::event::AgentEvent;
use arko_agents::task::TaskState;
use arko_agents::{HandoverThreshold, UserCommand};
use arko_workflows::prelude::*;
use tokio::sync::{mpsc, watch};
use uuid::Uuid;

use crate::agents::{self, MAIN};
use crate::providers::{self, OpenAiAuth, OpenAiWay};
use crate::remote::{self, Level};
use crate::ui::Output;

/// What the workers' handover size says in the settings, the terminal's and
/// the web page's.
#[cfg(any(feature = "tui", test))]
pub(crate) const WORKERS_ABOUT: &str = "A model's or worker's own size comes first. The model caps it. Workers follow a change from their next step.";

/// The smallest handover size `/handover-at` takes. A fresh conversation
/// (the instructions, the tools, the task, and the report) starts at about
/// a tenth of it, so a smaller size would hand over again and again.
pub const MIN_TOKENS: usize = 20_000;

/// The command channels of the runs the session's tools are bound to, by
/// run ID.
#[derive(Debug, Default)]
pub struct Runs {
    channels: Mutex<HashMap<Uuid, mpsc::WeakSender<UserCommand>>>,
    /// The run asked for a handover as soon as it is bound, meaning the main
    /// agent's, whose next turn starts with one (`/handover` while no turn
    /// runs). Asked then, before its first request, the report comes
    /// first, with the turn's message in view.
    handover_on_bind: Mutex<Option<Uuid>>,
}

impl Runs {
    /// Keeps run `run`'s channel (a run bound again replaces its old one).
    pub fn bind(&self, run: Uuid, sender: mpsc::WeakSender<UserCommand>) {
        {
            let mut channels = crate::lock(&self.channels);
            channels.retain(|_, sender| sender.strong_count() > 0);
            channels.insert(run, sender);
        }
        let mut due = crate::lock(&self.handover_on_bind);
        if *due == Some(run) && self.send(run, UserCommand::RequestHandover) {
            *due = None;
        }
    }

    /// Sends `command` to run `run`, and false when it isn't running.
    pub fn send(&self, run: Uuid, command: UserCommand) -> bool {
        let sender = crate::lock(&self.channels)
            .get(&run)
            .and_then(mpsc::WeakSender::upgrade);
        sender.is_some_and(|sender| sender.try_send(command).is_ok())
    }
}

/// The main agent's runs the user asked for a handover (`/handover`, or
/// `/handover-at` under the agent's context) that hasn't happened yet. The
/// terminal and the feed say whose the handover is when it starts. By run
/// ID, so tests running at once don't meet.
static USER_ASKED: Mutex<Vec<Uuid>> = Mutex::new(Vec::new());

fn user_asked(run: Uuid, asked: bool) {
    let mut runs = crate::lock(&USER_ASKED);
    runs.retain(|other| *other != run);
    if asked {
        runs.push(run);
    }
}

/// What the terminal and the feed say when run `run`'s handover starts,
/// at `input_tokens`.
pub fn requested_text(run: Uuid, input_tokens: usize) -> String {
    let asked = if crate::lock(&USER_ASKED).contains(&run) {
        "you asked, "
    } else {
        ""
    };
    format!(
        "the agent is writing a handover report ({asked}at {} tokens)",
        about(input_tokens)
    )
}

/// What the terminal and the feed say when Claude Code compacted the
/// conversation, from `input_tokens` to `compacted_tokens`.
pub fn compacted_text(input_tokens: usize, compacted_tokens: Option<usize>) -> String {
    match compacted_tokens {
        Some(after) => format!(
            "Claude Code compacted the conversation from {} to {} tokens",
            about(input_tokens),
            about(after)
        ),
        None => format!(
            "Claude Code compacted the conversation at {} tokens",
            about(input_tokens)
        ),
    }
}

/// What became of a request for a handover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    /// The running agent hands over at its next step.
    Now,
    /// It hands over when its next turn starts.
    Next,
    /// A handover is under way already.
    Already,
}

/// Handover sizes for worker models and individual runs.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct WorkerSizes {
    /// By canonical model name, including the provider prefix.
    #[serde(
        default,
        rename = "model_handover_at",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub models: BTreeMap<String, usize>,
    /// By task ID, which stays the same across handovers.
    #[serde(
        default,
        rename = "worker_handover_at",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub runs: BTreeMap<Uuid, usize>,
    /// The size given as the session started (`--handover-at`) for the
    /// workers on a model, by canonical model name. It is their configured
    /// size, which the sizes above and the workers' size outrank, and which
    /// a raised window doesn't move as it moves a default ([`automatic`]).
    #[serde(
        default,
        rename = "given_handover_at",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub given: BTreeMap<String, usize>,
}

impl WorkerSizes {
    fn at(&self, model: &arko_ai::Model, run: Option<Uuid>) -> Option<usize> {
        run.and_then(|id| self.runs.get(&id).copied())
            .or_else(|| self.models.get(&worker_model_key(model)).copied())
    }

    /// Whether `configured` is the size given for the workers on `model`.
    fn given(&self, model: &arko_ai::Model, configured: usize) -> bool {
        self.given.get(&worker_model_key(model)) == Some(&configured)
    }
}

/// The model name used to look up worker sizes. OpenRouter model slugs are
/// case-insensitive. Private preset names keep their spelling.
pub(crate) fn worker_model_key(model: &arko_ai::Model) -> String {
    let mut name = providers::model_name(model);
    if model.provider == arko_ai::Provider::OpenRouter && !model.id.starts_with('@') {
        name.make_ascii_lowercase();
    }
    name
}

pub(crate) fn worker_model_label(model: &arko_ai::Model) -> String {
    let key = worker_model_key(model);
    if model.provider == arko_ai::Provider::OpenRouter {
        key
    } else {
        providers::short_model_name(&key)
    }
}

/// The main agent's handover size and the workers', and the watch that
/// asks for the main agent's handovers.
pub struct Handover {
    runs: Arc<Runs>,
    /// The size the user set, which the main agent's runs hand over at in
    /// place of the configured one. Unset, the configured one applies.
    threshold: HandoverThreshold,
    /// The workers' group size. A size set for a model or a worker comes first.
    /// When none is set, the worker goes by its model's default. The model's
    /// room caps all sizes.
    workers: HandoverThreshold,
    worker_sizes: watch::Sender<Arc<WorkerSizes>>,
    /// How the session reaches OpenAI models, which decides what their
    /// models leave room for (on the ChatGPT login, less).
    openai_auth: Arc<Mutex<OpenAiWay>>,
    /// The size the main agent's configuration hands over at.
    configured: AtomicUsize,
    /// The largest size the user can set, meaning what the main agent's model
    /// leaves room for (see `agents::max_handover`).
    most: AtomicUsize,
    /// The main agent's model, as [`configure_for`](Self::configure_for)
    /// last took it, for [`rewindow`](Self::rewindow).
    main_model: Mutex<Option<arko_ai::Model>>,
    /// The main agent compacts in Claude Code instead of handing over.
    compacts: AtomicBool,
    watch: Mutex<Watch>,
    /// The task watching the workflow's events.
    watching: Mutex<Option<tokio::task::JoinHandle<()>>>,
    output: Arc<Output>,
    feed: remote::Feed,
}

/// What the watch knows of the main agent's conversation.
#[derive(Debug, Default)]
struct Watch {
    /// The main agent's run, as its latest event says.
    run: Option<Uuid>,
    /// The input of its latest request, in tokens.
    input: Option<usize>,
    /// A handover was asked for (by Arko, or by the runtime at the size)
    /// and hasn't happened yet.
    asked: bool,
    /// The conversation started from a handover...
    fresh: bool,
    /// ...and its first request was this large.
    fresh_input: Option<usize>,
    /// A handover to ask for at the run's next event (asked for as a turn
    /// started, before its run was bound).
    pending: bool,
    /// The user was told that the fresh conversation is over the size.
    warned: bool,
}

/// The most a run of `config` hands over at, in a session that reaches
/// OpenAI models by `openai_auth` with the context windows `windows` on the
/// ChatGPT login, meaning what its model leaves room for, else (a model whose
/// window isn't known) its configured size, as [`Handover::at`] says it.
pub(crate) fn run_most(
    config: &arko_agents::AgentConfig,
    openai_auth: Option<OpenAiAuth>,
    windows: &arko_ai::ChatGptWindows,
) -> Option<usize> {
    agents::max_handover(&config.llm_config.model, openai_auth, windows).or_else(|| {
        config
            .handover
            .as_ref()
            .and_then(|handover| handover.at_input_tokens)
    })
}

/// The size an agent on `model` goes by when its configuration hands over at
/// `configured` and no size is set for it, in a session that reaches OpenAI
/// models by `way`. A configuration keeps its model's default at the usual
/// window ([`agents::configured_handover`]), and on the ChatGPT login that
/// default moves with a raised window ([`crate::context_window`]), as Codex's
/// compaction point does. Any other size was given, and stays. `None` when
/// the configured size applies.
pub(crate) fn automatic(
    model: &arko_ai::Model,
    configured: usize,
    way: &OpenAiWay,
) -> Option<usize> {
    let (auth, windows) = (way.of(model), way.windows());
    if windows.get(&model.id).is_none() || configured != agents::configured_handover(model, auth) {
        return None;
    }
    Some(agents::default_handover(model, auth, windows))
}

/// [`automatic`] for a run of `config`.
fn automatic_of(config: &arko_agents::AgentConfig, way: &OpenAiWay) -> Option<usize> {
    let configured = config.handover.as_ref()?.at_input_tokens?;
    automatic(&config.llm_config.model, configured, way)
}

impl Drop for Handover {
    fn drop(&mut self) {
        if let Some(task) = crate::lock(&self.watching).take() {
            task.abort();
        }
    }
}

impl Handover {
    /// Uses the sizes the user set for the session, if any.
    pub fn new(
        runs: Arc<Runs>,
        at: Option<usize>,
        workers_at: Option<usize>,
        worker_sizes: WorkerSizes,
        output: Arc<Output>,
        feed: remote::Feed,
    ) -> Self {
        let openai_auth = Arc::new(Mutex::new(OpenAiWay::default()));
        // Each run goes by at most what its model leaves room for.
        let most = |threshold: HandoverThreshold| {
            let auth = openai_auth.clone();
            threshold.with_most(move |config| {
                let way = crate::lock(&auth).clone();
                run_most(config, way.of(&config.llm_config.model), way.windows())
            })
        };
        // Without a size set, a run whose configuration has its model's
        // default goes by the default of the model's window as it is now.
        let automatic = |shared: &HandoverThreshold| {
            let (shared, auth) = (shared.clone(), openai_auth.clone());
            move |config: &arko_agents::AgentConfig| {
                if shared.get().is_some() {
                    return None;
                }
                let way = crate::lock(&auth).clone();
                automatic_of(config, &way)
            }
        };
        let main = HandoverThreshold::new(at);
        let threshold = most(main.clone()).with_each({
            let automatic = automatic(&main);
            move |config, _| automatic(config)
        });
        let (worker_sizes, sizes) = watch::channel(Arc::new(worker_sizes));
        let group = HandoverThreshold::new(workers_at);
        let workers = most(group.clone()).with_each({
            let automatic = automatic(&group);
            move |config, id| {
                let snapshot = Arc::clone(&sizes.borrow());
                let model = &config.llm_config.model;
                let given = config
                    .handover
                    .as_ref()
                    .and_then(|handover| handover.at_input_tokens)
                    .is_some_and(|configured| snapshot.given(model, configured));
                snapshot
                    .at(model, Some(id))
                    .or_else(|| (!given).then(|| automatic(config)).flatten())
            }
        });
        Self {
            runs,
            threshold,
            workers,
            worker_sizes,
            openai_auth,
            configured: AtomicUsize::new(usize::MAX),
            most: AtomicUsize::new(usize::MAX),
            main_model: Mutex::default(),
            compacts: AtomicBool::new(false),
            watch: Mutex::default(),
            watching: Mutex::default(),
            output,
            feed,
        }
    }

    /// Where the runs' command channels are kept.
    #[cfg(test)]
    pub fn runs(&self) -> Arc<Runs> {
        self.runs.clone()
    }

    /// The size the main agent hands over at, meaning the one the user set, else
    /// the configured one (or its model's default for the window now, see
    /// [`automatic`]), up to what its model leaves room for.
    pub fn at(&self) -> usize {
        self.threshold
            .get()
            .unwrap_or_else(|| self.automatic_main())
            .min(self.most())
    }

    /// The main agent's configured size, or its model's default for the
    /// window now when that is what it holds.
    fn automatic_main(&self) -> usize {
        let configured = self.configured.load(Ordering::SeqCst);
        let model = crate::lock(&self.main_model).clone();
        let way = crate::lock(&self.openai_auth).clone();
        model
            .and_then(|model| automatic(&model, configured, &way))
            .unwrap_or(configured)
    }

    /// The largest size the user can set.
    pub fn most(&self) -> usize {
        self.most.load(Ordering::SeqCst)
    }

    /// The size the user set, as the workflow gives it to the main agent's
    /// runs.
    pub fn threshold(&self) -> HandoverThreshold {
        self.threshold.clone()
    }

    /// The size the user set for the workers, as the workflow gives it to
    /// their runs (each capped by its own model).
    pub fn workers_threshold(&self) -> HandoverThreshold {
        self.workers.clone()
    }

    /// The size the user set for the workers, if any. Each worker hands
    /// over at it, or at less where its model leaves less room.
    pub fn workers_at(&self) -> Option<usize> {
        self.workers.get()
    }

    /// Sets the size the workers hand over at, larger or smaller, meaning the
    /// running ones from their next check on, and the ones started,
    /// continued, or resumed later. Each goes by it up to what its own
    /// model leaves room for ([`worker_most`](Self::worker_most)).
    pub fn set_workers_at(&self, tokens: usize) {
        self.workers.set(Some(tokens));
    }

    /// The largest size a worker on `model` hands over at, when its limit
    /// is known.
    pub fn worker_most(&self, model: &arko_ai::Model) -> Option<usize> {
        let way = crate::lock(&self.openai_auth).clone();
        agents::max_handover(model, way.of(model), way.windows())
    }

    /// Publishes the session's per-model and per-worker sizes to the running workers.
    pub fn set_worker_sizes(&self, sizes: &WorkerSizes) {
        self.worker_sizes.send_replace(Arc::new(sizes.clone()));
    }

    /// The size a worker on `model` inherits if neither it nor its model has a size set.
    pub fn worker_group_at(
        &self,
        model: &arko_ai::Model,
        configured: Option<usize>,
    ) -> Option<usize> {
        let at = self.workers.get().or_else(|| {
            let configured = configured?;
            if Arc::clone(&self.worker_sizes.borrow()).given(model, configured) {
                return Some(configured);
            }
            let way = crate::lock(&self.openai_auth).clone();
            Some(automatic(model, configured, &way).unwrap_or(configured))
        })?;
        Some(self.cap_worker_at(model, configured, at))
    }

    fn cap_worker_at(&self, model: &arko_ai::Model, configured: Option<usize>, at: usize) -> usize {
        self.worker_most(model)
            .or(configured)
            .map_or(at, |most| at.min(most))
    }

    /// The effective size a new worker on this model goes by.
    pub fn new_worker_at(
        &self,
        model: &arko_ai::Model,
        configured: Option<usize>,
    ) -> Option<usize> {
        self.worker_at(model, configured, None)
    }

    /// The size a worker goes by, including its own size when `run` is given.
    pub fn worker_at(
        &self,
        model: &arko_ai::Model,
        configured: Option<usize>,
        run: Option<Uuid>,
    ) -> Option<usize> {
        self.worker_size(model, configured, run).0
    }

    /// The size a worker goes by and whether it was set for the model or run.
    pub fn worker_size(
        &self,
        model: &arko_ai::Model,
        configured: Option<usize>,
        run: Option<Uuid>,
    ) -> (Option<usize>, bool) {
        let snapshot = Arc::clone(&self.worker_sizes.borrow());
        if let Some(at) = snapshot.at(model, run) {
            (Some(self.cap_worker_at(model, configured, at)), true)
        } else {
            (self.worker_group_at(model, configured), false)
        }
    }

    /// Whether the main agent compacts in Claude Code at the size, instead
    /// of handing over.
    pub fn compacts(&self) -> bool {
        self.compacts.load(Ordering::SeqCst)
    }

    /// The main agent's configuration, as the workflow runs it (the saved
    /// one in a resumed session), hands over at `configured`, and its model
    /// leaves room up to `most` (`None` when its limit isn't known, then
    /// up to the configured size). The size the user set stays as set, and
    /// so does a configured size over `most` (a session saved before sizes
    /// were held under the model's room). Each run goes by at most what its
    /// model leaves room for, and [`at`](Self::at) says the size the
    /// current conversation goes by. (A conversation on a smaller model
    /// doesn't lower the size for one on a larger model.)
    fn configure(&self, configured: Option<usize>, most: Option<usize>) {
        let configured = configured.unwrap_or(usize::MAX);
        let most = most.unwrap_or(configured);
        self.configured.store(configured, Ordering::SeqCst);
        self.most.store(most, Ordering::SeqCst);
    }

    /// Takes a change of the context windows on the ChatGPT login
    /// ([`crate::context_window`]), which moves the most the user can set
    /// for the main agent. The workers' runs read their windows at each
    /// check.
    pub fn rewindow(&self) {
        let Some(model) = crate::lock(&self.main_model).clone() else {
            return;
        };
        let way = crate::lock(&self.openai_auth).clone();
        let configured = self.configured.load(Ordering::SeqCst);
        self.configure(
            Some(configured),
            agents::max_handover(&model, way.of(&model), way.windows()),
        );
    }

    /// The input of the main agent's latest request.
    pub fn input(&self) -> Option<usize> {
        crate::lock(&self.watch).input
    }

    /// Sets the size the main agent hands over at, up to the largest it
    /// can be. Its runs go by it from their next check on. Returns the size
    /// set.
    pub fn set_at(&self, tokens: usize) -> usize {
        let tokens = tokens.min(self.most());
        self.threshold.set(Some(tokens));
        tokens
    }

    /// Asks the main agent, which is working, for a handover at its next
    /// step.
    pub fn ask_now(&self) -> Asked {
        let mut watch = crate::lock(&self.watch);
        if watch.asked {
            return Asked::Already;
        }
        match watch.run {
            Some(run) if self.runs.send(run, UserCommand::RequestHandover) => {
                watch.asked = true;
                user_asked(run, true);
            }
            // The turn's run isn't bound yet, so at its first event.
            _ => watch.pending = true,
        }
        Asked::Now
    }

    /// Asks the main agent, which isn't working, for a handover when its
    /// next turn starts, in run `run`, its conversation's.
    pub fn ask_next(&self, run: Uuid) -> Asked {
        *crate::lock(&self.runs.handover_on_bind) = Some(run);
        user_asked(run, true);
        Asked::Next
    }

    /// The main agent's conversation is now run `run`'s, whose latest
    /// request was `input` tokens (`/resume`), or a new one the next
    /// message starts (`None`, `/new`). A handover asked for the next turn
    /// of the conversation left stays asked of its run, for when it goes on.
    pub fn switch(&self, run: Option<Uuid>, input: Option<usize>) {
        let due = *crate::lock(&self.runs.handover_on_bind);
        let mut watch = crate::lock(&self.watch);
        if let Some(old) = watch.run.filter(|old| Some(*old) != due) {
            user_asked(old, false);
        }
        *watch = Watch {
            run,
            input,
            ..Watch::default()
        };
    }

    /// Watches the main agent's events in `workflow` (in place of the
    /// workflow watched before). [`configure_for`](Self::configure_for)
    /// says which conversation's configuration its sizes go by.
    pub fn watch(self: &Arc<Self>, workflow: &Workflow) {
        let mut events = workflow.subscribe_events_lossless();
        let handover = Arc::downgrade(self);
        let task = tokio::spawn(async move {
            loop {
                let Some(event) = events.recv().await else {
                    break;
                };
                let Some(handover) = handover.upgrade() else {
                    break;
                };
                handover.event(&event);
            }
        });
        if let Some(old) = crate::lock(&self.watching).replace(task) {
            old.abort();
        }
    }

    /// The main agent's conversation runs on `main`, in a session that
    /// reaches OpenAI models by `openai_auth`, meaning its handover size, the most
    /// the user can set, and whether it compacts in Claude Code go by it
    /// from now on (the conversation the session opens in, one it goes back
    /// to, a new one). The workers' sizes go by the way as it changes.
    pub fn configure_for(&self, main: &arko_agents::AgentConfig, openai_auth: &OpenAiWay) {
        *crate::lock(&self.openai_auth) = openai_auth.clone();
        *crate::lock(&self.main_model) = Some(main.llm_config.model.clone());
        self.configure(
            main.handover
                .as_ref()
                .and_then(|handover| handover.at_input_tokens),
            agents::max_handover(
                &main.llm_config.model,
                openai_auth.of(&main.llm_config.model),
                openai_auth.windows(),
            ),
        );
        self.compacts
            .store(agents::compacts(main), Ordering::SeqCst);
    }

    fn event(&self, event: &WorkflowEvent) {
        if event.agent_name != MAIN {
            return;
        }
        let mut watch = crate::lock(&self.watch);
        if watch.run != Some(event.agent_run_id) {
            *watch = Watch {
                run: Some(event.agent_run_id),
                pending: watch.pending,
                ..Watch::default()
            };
        }
        match &event.event {
            AgentEvent::ModelCallUsageReported(usage) => {
                let size = usage.context_size();
                watch.input = Some(size);
                if watch.fresh && watch.fresh_input.is_none() {
                    watch.fresh_input = Some(size);
                }
            }
            AgentEvent::HandoverRequested { .. } => watch.asked = true,
            AgentEvent::ConversationHandedOver { .. }
            | AgentEvent::ConversationCompacted { .. } => {
                user_asked(event.agent_run_id, false);
                // The old conversation's size is no longer the agent's.
                watch.input = None;
                watch.asked = false;
                watch.fresh = true;
                watch.fresh_input = None;
                watch.warned = false;
            }
            // A turn that ends drops the handover or compaction it hadn't
            // made. Arko asks again in the next turn when it is still due.
            AgentEvent::TaskStateChanged(TaskState::Completed { .. }) => {
                user_asked(event.agent_run_id, false);
                watch.asked = false;
            }
            _ => {}
        }
        self.ask_if_due(&mut watch);
    }

    /// Asks the running main agent for the handover the user asked for as
    /// its turn started, and tells the user when a fresh conversation
    /// starts over the handover size. The runtime hands over at the size
    /// by itself.
    fn ask_if_due(&self, watch: &mut Watch) {
        let Some(run) = watch.run else {
            return;
        };
        if watch.pending {
            if self.runs.send(run, UserCommand::RequestHandover) {
                user_asked(run, true);
                watch.pending = false;
                watch.asked = true;
            }
            return;
        }
        // A conversation that starts over the size would start over it
        // again after another handover, so the runtime doesn't hand it over.
        let at = self.at();
        let Some(first) = watch.fresh_input.filter(|first| *first >= at) else {
            return;
        };
        if std::mem::replace(&mut watch.warned, true) {
            return;
        }
        let text = if self.compacts() {
            format!(
                "The main agent's compacted conversation started at {} tokens, over the handover size ({}), so Claude Code doesn't compact it again. /handover-at sets a larger size.",
                about(first),
                about(at)
            )
        } else {
            format!(
                "The main agent's fresh conversation started at {} tokens, over the handover size ({}), so it doesn't hand over again in it. /handover-at sets a larger size.",
                about(first),
                about(at)
            )
        };
        self.output.line(&self.output.warn(&text));
        self.feed.notice(Level::Warn, &text);
    }
}

/// Whose handover size `/handover-at` says or sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Whose<'a> {
    /// The main agent's and the workers' (`/handover-at 950k`).
    Both,
    /// The main agent's (`/handover-at main 950k`).
    Main,
    /// The workers' (`/handover-at workers 950k`).
    Workers,
    /// A worker or model name.
    Named(&'a str),
}

/// Reads the target and size. A size by itself applies to both groups.
pub fn whose(argument: &str) -> (Whose<'_>, &str) {
    let argument = argument.trim();
    let (first, rest) = argument
        .split_once(char::is_whitespace)
        .map_or((argument, ""), |(first, rest)| (first, rest.trim()));
    match first.to_ascii_lowercase().as_str() {
        "main" => (Whose::Main, rest),
        "workers" | "worker" => (Whose::Workers, rest),
        _ if first.is_empty()
            || parse_tokens(first).is_ok()
            || (rest.is_empty()
                && !is_worker_name(first)
                && providers::resolve_model(first).is_err()) =>
        {
            (Whose::Both, argument)
        }
        _ => (Whose::Named(first), rest),
    }
}

/// Reads a group size. A lone word may be a mistyped model name instead.
pub(crate) fn parse_group_size(whose: Whose<'_>, size: &str) -> Result<usize, String> {
    parse_tokens(size).map_err(|error| {
        if whose == Whose::Both
            && size.starts_with(|c: char| c.is_ascii_alphabetic())
            && !size.contains(char::is_whitespace)
            && let Some(model) = providers::model_suggestion(size)
        {
            format!("`{size}` isn't a number of tokens or a model. Did you mean {model}?")
        } else {
            error
        }
    })
}

/// Whether `name` has the form of a worker handle.
pub(crate) fn is_worker_name(name: &str) -> bool {
    name.strip_prefix(['r', 'R']).is_some_and(|number| {
        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
    })
}

/// Sets the size for a named target, or removes it with `default`.
pub(crate) fn set_size<K: Ord>(
    sizes: &mut BTreeMap<K, usize>,
    key: K,
    size: &str,
) -> Result<(), String> {
    if size.eq_ignore_ascii_case("default") {
        sizes.remove(&key);
    } else {
        sizes.insert(key, parse_tokens(size)?);
    }
    Ok(())
}

/// A model or worker's size on its own line.
pub(crate) fn size_text(
    subject: &str,
    size: usize,
    asked: Option<usize>,
    whose: &str,
    inherited: Option<&str>,
) -> String {
    let reason = if asked.is_some_and(|asked| size < asked) {
        format!(", the largest size Arko allows for {whose} model")
    } else {
        inherited
            .map(|source| format!(", {source}"))
            .unwrap_or_default()
    };
    format!("{subject} at {} tokens of input{reason}.", shown(size))
}

/// Reads a handover size, a number of tokens, as `/handover-at` takes it,
/// such as `200000`, `200,000`, `200_000`, `200k`, `950k`, `1.2M`, or `1M`
/// (`k` and `M` in either case, with a decimal point before them). The
/// size is kept as given, to the token, and a part of a token is refused.
/// It is at least [`MIN_TOKENS`] (20,000). There is no largest here, as a
/// size that is set is held under what the agent's model leaves room for.
pub fn parse_tokens(text: &str) -> Result<usize, String> {
    let text = text.trim();
    let invalid = || format!("`{text}` isn't a number of tokens, such as 200000, 200k or 1.2M.");
    let (number, places): (&str, usize) = match text.strip_suffix(['k', 'K']) {
        Some(number) => (number, 3),
        None => match text.strip_suffix(['m', 'M']) {
            Some(number) => (number, 6),
            None => (text, 0),
        },
    };
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    let digits = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
    // `,` and `_` only between groups of three digits of the whole part.
    let groups: Vec<&str> = whole.split([',', '_']).collect();
    if !groups.iter().all(|group| digits(group)) || !(fraction.is_empty() || digits(fraction)) {
        return Err(invalid());
    }
    if groups.len() > 1 && (groups[0].len() > 3 || groups[1..].iter().any(|group| group.len() != 3))
    {
        return Err(format!(
            "`{text}` isn't a number of tokens. Use , or _ only between groups of three digits, and a point for decimals, as in 1.2M."
        ));
    }
    // In whole tokens, `1.2M` is 1,200,000, `1.2345k` isn't whole.
    let fraction = fraction.trim_end_matches('0');
    if fraction.len() > places {
        return Err(format!("`{text}` isn't a whole number of tokens."));
    }
    let number = format!("{}{fraction:0<places$}", groups.concat())
        .parse::<u128>()
        .map_err(|_| invalid())?;
    let tokens = usize::try_from(number).map_err(|_| invalid())?;
    if tokens < MIN_TOKENS {
        return Err(format!(
            "{tokens} tokens is too small, because an agent's fresh conversation would start near it. Give at least {MIN_TOKENS}."
        ));
    }
    Ok(tokens)
}

/// A handover size as the user reads it, such as `250k` for whole thousands, else
/// all of it (`250,500`), never rounded.
pub fn shown(tokens: usize) -> String {
    if tokens.is_multiple_of(1000) {
        return format!("{}k", tokens / 1000);
    }
    let digits = tokens.to_string();
    let mut grouped = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// A measured size, such as a request's input, as `642k` for 642,400 and
/// `1.2M` for 1,200,000.
pub fn about(tokens: usize) -> String {
    remote::protocol::tokens(tokens as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_read_with_separators_or_k() {
        assert_eq!(parse_tokens("200000"), Ok(200_000));
        assert_eq!(parse_tokens(" 200,000 "), Ok(200_000));
        assert_eq!(parse_tokens("200_000"), Ok(200_000));
        assert_eq!(parse_tokens("250k"), Ok(250_000));
        assert!(parse_tokens("lots").unwrap_err().contains("isn't a number"));
        assert!(parse_tokens("").is_err());
        assert!(parse_tokens("-5").is_err());
        assert!(parse_tokens("5k").unwrap_err().contains("too small"));
        assert!(parse_tokens("99999999999999999999999k").is_err());
        // Millions, and a decimal point before k or M.
        assert_eq!(parse_tokens("1M"), Ok(1_000_000));
        assert_eq!(parse_tokens("1m"), Ok(1_000_000));
        assert_eq!(parse_tokens("1.2M"), Ok(1_200_000));
        assert_eq!(parse_tokens("950k"), Ok(950_000));
        assert_eq!(parse_tokens("1,000,000"), Ok(1_000_000));
        assert_eq!(parse_tokens("250.5k"), Ok(250_500));
        assert!(
            parse_tokens("1.2345k")
                .unwrap_err()
                .contains("whole number")
        );
        assert!(parse_tokens("1.5").unwrap_err().contains("whole number"));
        assert!(
            parse_tokens("1.0000000001M")
                .unwrap_err()
                .contains("whole number")
        );
        assert_eq!(parse_tokens("1.0000000000M"), Ok(1_000_000));
        assert_eq!(parse_tokens("20000.0"), Ok(20_000));
        assert_eq!(parse_tokens("1.M"), Ok(1_000_000));
        // Separators only between groups of three digits.
        for text in ["1,2M", "1_2M", "9,50k", "1,0000k"] {
            assert!(
                parse_tokens(text)
                    .unwrap_err()
                    .contains("a point for decimals"),
                "{text}"
            );
        }
        for text in [",950k", "950k,", "1,,000,000", "1.2,5M", "950 k"] {
            assert!(parse_tokens(text).is_err(), "{text}");
        }
        assert_eq!(parse_tokens("1_000_000"), Ok(1_000_000));
        assert_eq!(parse_tokens("1,234.5k"), Ok(1_234_500));
        assert!(parse_tokens(".5M").is_err());
        assert!(parse_tokens("1.2.3M").is_err());
        assert!(parse_tokens("M").is_err());
        // Shown as it is, never rounded.
        assert_eq!(shown(250_000), "250k");
        assert_eq!(shown(250_500), "250,500");
        assert_eq!(shown(1_234_567), "1,234,567");
    }

    #[test]
    fn whose_size_is_the_first_word() {
        assert_eq!(whose("950k"), (Whose::Both, "950k"));
        assert_eq!(whose(" main 950k "), (Whose::Main, "950k"));
        assert_eq!(whose("workers 950,000"), (Whose::Workers, "950,000"));
        assert_eq!(whose("Worker"), (Whose::Workers, ""));
        assert_eq!(whose(""), (Whose::Both, ""));
        assert_eq!(whose("agy:neon 500k"), (Whose::Named("agy:neon"), "500k"));
        assert_eq!(whose("r3 default"), (Whose::Named("r3"), "default"));
        assert_eq!(whose("cc:opus"), (Whose::Named("cc:opus"), ""));
        assert_eq!(whose("lots"), (Whose::Both, "lots"));
        assert_eq!(whose("5k"), (Whose::Both, "5k"));
        assert_eq!(whose("lots 250k"), (Whose::Named("lots"), "250k"));
    }

    #[test]
    fn models_do_not_use_reserved_handover_targets() {
        for name in ["main", "workers", "worker"] {
            assert!(providers::resolve_model(name).is_err(), "{name}");
        }
        let known = arko_ai::Model::all()
            .iter()
            .map(providers::model_name)
            .collect::<Vec<_>>();
        let aliases = providers::ALIASES.iter().map(|(alias, _)| *alias);
        let agy_names = providers::AGY_MODELS
            .iter()
            .flat_map(|(full, short)| [*full, *short]);
        for name in known
            .iter()
            .map(String::as_str)
            .chain(aliases)
            .chain(agy_names)
        {
            assert_eq!(whose(name), (Whose::Named(name), ""), "{name}");
            assert!(!is_worker_name(name), "{name}");
        }
    }

    #[test]
    fn model_sizes_are_published_while_workers_read_them() {
        let (handover, _) = handover_at(&Arc::default(), None);
        let handover = Arc::new(handover);
        let neon = providers::resolve_model("neon").unwrap();
        let agy = providers::resolve_model("agy:neon").unwrap();
        let (neon_name, agy_name) = (providers::model_name(&neon), providers::model_name(&agy));
        let sizes = move |api, plan| WorkerSizes {
            models: [(neon_name.clone(), api), (agy_name.clone(), plan)].into(),
            ..WorkerSizes::default()
        };
        handover.set_worker_sizes(&sizes(50_000, 90_000));
        let (sent, done) = std::sync::mpsc::channel();
        let begin = Arc::new(std::sync::Barrier::new(5));
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let (handover, neon, agy, sent, begin) = (
                    handover.clone(),
                    neon.clone(),
                    agy.clone(),
                    sent.clone(),
                    begin.clone(),
                );
                std::thread::spawn(move || {
                    begin.wait();
                    for _ in 0..2_000 {
                        assert!(matches!(
                            handover.worker_at(&neon, Some(200_000), None),
                            Some(50_000 | 60_000)
                        ));
                        assert!(matches!(
                            handover.worker_at(&agy, Some(200_000), None),
                            Some(90_000 | 100_000)
                        ));
                    }
                    sent.send(()).unwrap();
                })
            })
            .collect();
        let writer = std::thread::spawn(move || {
            begin.wait();
            for i in 0..2_000 {
                let at = 50_000 + 10_000 * (i % 2);
                handover.set_worker_sizes(&sizes(at, at + 40_000));
            }
            sent.send(()).unwrap();
        });
        for _ in 0..5 {
            done.recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
        }
        writer.join().unwrap();
        for reader in readers {
            reader.join().unwrap();
        }
    }

    /// Unset, a worker goes by its configured size. Set, every worker goes
    /// by the workers' size, each up to what its own model leaves room for.
    #[test]
    fn each_worker_goes_by_the_workers_size_up_to_its_models_room() {
        let runs = Arc::new(Runs::default());
        let (handover, _) = handover_at(&runs, None);
        let opus = agents::resolve_model("cc:opus").unwrap();
        let luna = agents::resolve_model("luna").unwrap();
        assert_eq!(
            handover.worker_at(&opus, Some(500_000), None),
            Some(500_000)
        );
        assert_eq!(handover.workers_threshold().get(), None);
        handover.set_workers_at(2_000_000);
        assert_eq!(handover.workers_at(), Some(2_000_000));
        assert_eq!(
            handover.worker_at(&opus, Some(500_000), None),
            Some(950_000)
        );
        let most = agents::max_handover(&luna, None, &arko_ai::ChatGptWindows::default()).unwrap();
        assert!(most < 950_000);
        assert_eq!(handover.worker_at(&luna, Some(200_000), None), Some(most));
        handover.set_workers_at(300_000);
        assert_eq!(
            handover.worker_at(&opus, Some(500_000), None),
            Some(300_000)
        );
        assert_eq!(handover.workers_threshold().get(), Some(300_000));
    }

    fn event(run: Uuid, event: AgentEvent) -> WorkflowEvent {
        WorkflowEvent {
            timestamp: chrono::Utc::now(),
            workflow_run_id: Uuid::nil(),
            agent_name: MAIN.into(),
            agent_run_id: run,
            event,
        }
    }

    fn usage(input: usize) -> AgentEvent {
        AgentEvent::ModelCallUsageReported(
            serde_json::from_value(serde_json::json!({
                "call_id": "c", "provider": "openai", "model": "gpt-6-luna",
                "input_tokens": input, "output_tokens": 10,
            }))
            .unwrap(),
        )
    }

    fn handover_at(runs: &Arc<Runs>, at: Option<usize>) -> (Handover, remote::Feed) {
        let feed = remote::Feed::new(MAIN);
        let handover = Handover::new(
            runs.clone(),
            at,
            None,
            WorkerSizes::default(),
            Arc::new(Output::new(None, true)),
            feed.clone(),
        );
        (handover, feed)
    }

    /// The feed's notices.
    fn notices(feed: &remote::Feed) -> Vec<String> {
        feed.subscribe()
            .0
            .items
            .iter()
            .map(|item| serde_json::to_value(item).unwrap())
            .filter(|item| item["kind"] == "notice")
            .map(|item| item["text"].as_str().unwrap_or_default().to_string())
            .collect()
    }

    /// The size the user set is the threshold the main agent's runs go by,
    /// larger or smaller than the configured one, up to what the model
    /// leaves room for. Unset (as a session starts without one), the
    /// configured one applies, and a resumed session's size stays. A
    /// conversation on a model with less room goes by that room, and the
    /// size stays as set for one with more.
    #[test]
    fn the_size_set_is_the_runs_threshold_up_to_the_models_room() {
        let runs = Arc::new(Runs::default());
        let (handover, _) = handover_at(&runs, None);
        handover.configure(Some(250_000), Some(950_000));
        assert_eq!(handover.at(), 250_000);
        assert_eq!(handover.threshold().get(), None);
        assert_eq!(handover.set_at(2_000_000), 950_000);
        assert_eq!(handover.set_at(300_000), 300_000);
        assert_eq!(handover.threshold().get(), Some(300_000));
        assert_eq!(handover.set_at(100_000), 100_000);
        assert_eq!(handover.at(), 100_000);

        // A resumed session's size, and a model with less room.
        let (handover, _) = handover_at(&runs, Some(600_000));
        handover.configure(Some(250_000), Some(950_000));
        assert_eq!(handover.at(), 600_000);
        handover.configure(Some(250_000), Some(400_000));
        assert_eq!(handover.at(), 400_000);
        assert_eq!(handover.threshold().get(), Some(600_000));
        handover.configure(Some(250_000), Some(950_000));
        assert_eq!(handover.at(), 600_000);
        // A model whose limit isn't known, up to the configured size.
        handover.configure(Some(250_000), None);
        assert_eq!(handover.set_at(300_000), 250_000);
        // A session saved at a size over the model's room goes by the room.
        let (handover, _) = handover_at(&runs, None);
        handover.configure(Some(240_000), Some(190_000));
        assert_eq!(handover.at(), 190_000);
        assert_eq!(handover.set_at(1_000_000), 190_000);
    }

    /// A raised window on the ChatGPT login moves the size of the agents on
    /// its model whose configuration holds the model's default, and only
    /// theirs. Workers on Opus and on Sol keep theirs, and a size the user
    /// set stays as set. Nothing is stored as a size of its own.
    #[test]
    fn a_raised_window_moves_only_its_models_automatic_size() {
        let runs = Arc::new(Runs::default());
        let (handover, _) = handover_at(&runs, None);
        let chatgpt = Some(OpenAiAuth::ChatGpt);
        let windows = arko_ai::ChatGptWindows::new();
        let way = OpenAiWay::new(chatgpt).with_windows(windows.clone());
        let model = |name: &str| crate::providers::resolve_model(name).unwrap();
        let (astra, opus, sol) = (model("gpt-6-astra"), model("opus"), model("gpt-6.1-sol"));
        let settings = |model: &arko_ai::Model| crate::agents::ModelSettings {
            model: crate::providers::model_name(model),
            effort: crate::agents::Effort::High,
            fast: false,
            cache_1h: false,
            handover_at: Some(agents::configured_handover(model, chatgpt)),
        };
        let mut main = crate::agents::main_config(&crate::agents::AgentSettings::for_test(
            &settings(&astra),
            &settings(&astra),
        ))
        .unwrap();
        main.handover = Some(arko_agents::HandoverConfig::at_input_tokens(222_800));
        handover.configure_for(&main, &way);
        let sizes = |handover: &Handover| {
            [&astra, &opus, &sol].map(|model| {
                handover.new_worker_at(model, Some(agents::configured_handover(model, chatgpt)))
            })
        };
        assert_eq!((handover.at(), handover.most()), (222_800, 258_400));
        assert_eq!(
            sizes(&handover),
            [Some(222_800), Some(950_000), Some(428_000)]
        );

        windows.set("gpt-6-astra", Some(872_000));
        handover.rewindow();
        assert_eq!((handover.at(), handover.most()), (762_800, 828_400));
        assert_eq!(
            sizes(&handover),
            [Some(762_800), Some(950_000), Some(428_000)]
        );
        assert_eq!(
            (handover.threshold().get(), handover.workers_at()),
            (None, None)
        );
        // A size configured as given, not as the default, stays, and so does
        // one given that is the default.
        assert_eq!(handover.new_worker_at(&astra, Some(300_000)), Some(300_000));
        handover.set_worker_sizes(&WorkerSizes {
            given: BTreeMap::from([(worker_model_key(&astra), 222_800)]),
            ..WorkerSizes::default()
        });
        assert_eq!(
            sizes(&handover),
            [Some(222_800), Some(950_000), Some(428_000)]
        );
        // Sizes set with /handover-at outrank it.
        handover.set_workers_at(120_000);
        assert_eq!(
            sizes(&handover),
            [Some(120_000), Some(120_000), Some(120_000)]
        );
        handover.workers_threshold().set(None);

        // The sizes the user sets stay as set, up to what the window leaves.
        handover.set_worker_sizes(&WorkerSizes {
            models: BTreeMap::from([(worker_model_key(&astra), 500_000)]),
            ..WorkerSizes::default()
        });
        assert_eq!(
            sizes(&handover),
            [Some(500_000), Some(950_000), Some(428_000)]
        );
        handover.set_worker_sizes(&WorkerSizes::default());
        handover.set_workers_at(300_000);
        assert_eq!(
            sizes(&handover),
            [Some(300_000), Some(300_000), Some(300_000)]
        );
        assert_eq!(handover.set_at(222_800), 222_800);
        assert_eq!(handover.at(), 222_800);

        // Back at the default, the automatic size is the default's again.
        handover.threshold().set(None);
        windows.set("gpt-6-astra", None);
        handover.rewindow();
        assert_eq!((handover.at(), handover.most()), (222_800, 258_400));
    }

    /// A run goes by at most what its model leaves room for, and by its
    /// configured size on a model whose window isn't known, as the size
    /// shown says.
    #[test]
    fn a_run_on_an_unknown_window_goes_by_its_configured_size() {
        let opus = crate::agents::ModelSettings {
            model: "claude-opus-5-5".into(),
            effort: crate::agents::Effort::High,
            fast: false,
            cache_1h: false,
            handover_at: None,
        };
        let mut config =
            crate::agents::main_config(&crate::agents::AgentSettings::for_test(&opus, &opus))
                .unwrap();
        assert_eq!(
            run_most(&config, None, &arko_ai::ChatGptWindows::default()),
            Some(950_000)
        );
        config.llm_config.model =
            crate::providers::resolve_model("openrouter:acme/unknown").unwrap();
        config.llm_config.model.max_input_tokens = 0;
        config.handover = Some(arko_agents::HandoverConfig::at_input_tokens(100_000));
        assert_eq!(
            run_most(&config, None, &arko_ai::ChatGptWindows::default()),
            Some(100_000)
        );
        let runs = Arc::new(Runs::default());
        let (handover, _) = handover_at(&runs, None);
        handover.configure(Some(100_000), None);
        assert_eq!(handover.set_at(920_000), 100_000, "as the size shown says");
    }

    /// The watch leaves the size to the runtime. It asks for no handover
    /// there. It warns once when a fresh conversation starts over the
    /// size, which the runtime then doesn't hand over.
    #[tokio::test]
    async fn the_watch_warns_of_a_fresh_conversation_over_the_size() {
        let runs = Arc::new(Runs::default());
        let (handover, feed) = handover_at(&runs, Some(100_000));
        handover.configure(Some(250_000), Some(950_000));
        let run = Uuid::new_v4();
        let (sender, mut commands) = mpsc::channel(8);
        runs.bind(run, sender.downgrade());
        handover.event(&event(run, usage(90_000)));
        handover.event(&event(run, usage(120_000)));
        assert!(commands.try_recv().is_err(), "the runtime hands over");
        handover.event(&event(
            run,
            AgentEvent::HandoverRequested {
                input_tokens: 120_000,
            },
        ));
        assert_eq!(handover.ask_now(), Asked::Already);
        handover.event(&event(
            run,
            AgentEvent::ConversationHandedOver {
                report: "R".into(),
                input_tokens: 120_000,
                handovers: 1,
            },
        ));
        handover.event(&event(run, usage(105_000)));
        handover.event(&event(run, usage(130_000)));
        assert!(commands.try_recv().is_err());
        assert_eq!(
            notices(&feed),
            [
                "The main agent's fresh conversation started at 105k tokens, over the handover size (100k), so it doesn't hand over again in it. /handover-at sets a larger size."
            ]
        );
        drop(sender);
    }

    #[test]
    fn a_fresh_conversation_uses_context_for_the_handover_warning() {
        let runs = Arc::new(Runs::default());
        let (handover, feed) = handover_at(&runs, Some(100_000));
        let run = Uuid::new_v4();
        handover.event(&event(
            run,
            AgentEvent::ConversationHandedOver {
                report: "R".into(),
                input_tokens: 120_000,
                handovers: 1,
            },
        ));
        let usage = serde_json::from_value(serde_json::json!({
            "call_id": "c", "provider": "antigravity", "model": "gemini-4-neon",
            "input_tokens": 1_200_000, "output_tokens": 1, "context_tokens": 92_000,
        }))
        .unwrap();
        handover.event(&event(run, AgentEvent::ModelCallUsageReported(usage)));
        let watch = crate::lock(&handover.watch);
        assert_eq!(watch.input, Some(92_000));
        assert_eq!(watch.fresh_input, Some(92_000));
        drop(watch);
        assert!(notices(&feed).is_empty());
    }

    /// A compaction resets the watch as a handover does, and a turn that
    /// ends drops a request it didn't act on, so `/handover` asks again.
    #[tokio::test]
    async fn the_watch_starts_over_after_a_compaction_or_a_turn() {
        let runs = Arc::new(Runs::default());
        let (handover, _) = handover_at(&runs, Some(100_000));
        handover.configure(Some(250_000), Some(950_000));
        let run = Uuid::new_v4();
        let (sender, mut commands) = mpsc::channel(8);
        runs.bind(run, sender.downgrade());
        let mut asked = || {
            std::iter::from_fn(|| commands.try_recv().ok())
                .filter(|command| matches!(command, UserCommand::RequestHandover))
                .count()
        };
        handover.event(&event(run, usage(110_000)));
        assert_eq!(handover.ask_now(), Asked::Now);
        assert_eq!(handover.ask_now(), Asked::Already);
        assert_eq!(asked(), 1);
        handover.event(&event(
            run,
            AgentEvent::TaskStateChanged(TaskState::Completed {
                summary: "Done.".into(),
            }),
        ));
        assert_eq!(
            handover.ask_now(),
            Asked::Now,
            "asked again in the next turn"
        );
        assert_eq!(asked(), 1);
        handover.event(&event(
            run,
            AgentEvent::ConversationCompacted {
                input_tokens: 120_000,
                compacted_tokens: Some(20_000),
            },
        ));
        assert_eq!(handover.input(), None);
        handover.event(&event(run, usage(25_000)));
        assert_eq!(handover.input(), Some(25_000));
        drop(sender);
    }

    #[test]
    fn a_compaction_is_told_with_its_sizes() {
        assert_eq!(
            compacted_text(642_400, Some(38_100)),
            "Claude Code compacted the conversation from 642k to 38.1k tokens"
        );
        assert_eq!(
            compacted_text(642_400, None),
            "Claude Code compacted the conversation at 642k tokens"
        );
    }

    /// A handover asked for while the agent doesn't work goes to its run
    /// as the next turn binds it, and one asked for as a turn starts, before
    /// its run is bound, at its first event.
    #[tokio::test]
    async fn a_handover_asked_between_turns_goes_to_the_next() {
        let runs = Arc::new(Runs::default());
        let (handover, _) = handover_at(&runs, None);
        let run = Uuid::new_v4();
        handover.event(&event(run, usage(50_000)));
        assert_eq!(handover.ask_next(run), Asked::Next);
        let (sender, mut commands) = mpsc::channel(8);
        runs.bind(Uuid::new_v4(), sender.downgrade());
        assert!(commands.try_recv().is_err(), "another run");
        runs.bind(run, sender.downgrade());
        assert!(matches!(
            commands.try_recv(),
            Ok(UserCommand::RequestHandover)
        ));
        runs.bind(run, sender.downgrade());
        assert!(commands.try_recv().is_err(), "once");
        // That turn ended, so its run's channel is closed.
        drop((sender, commands));

        let next = Uuid::new_v4();
        assert_eq!(handover.ask_now(), Asked::Now);
        let (sender, mut commands) = mpsc::channel(8);
        runs.bind(next, sender.downgrade());
        handover.event(&event(next, AgentEvent::AssistantResponseChunk("…".into())));
        assert!(matches!(
            commands.try_recv(),
            Ok(UserCommand::RequestHandover)
        ));
        assert_eq!(handover.ask_now(), Asked::Already);
    }
}
