//! The main agent uses `worker_options` to list available profiles and
//! models. `save_worker_profile` names a setup so `start_agent` can use it
//! through `profile`.
//!
//! Keys and plan usage can change during a session. Asking a tool for
//! current options keeps that changing list out of the cached prompt
//! prefix.
//!
//! Session profiles need no approval. Neither do project profiles Git
//! ignores in ordinary project folders. Other saves wait for user approval
//! in the tray ([`crate::approvals`]).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use arko_agents::{
    TaskContext, Tool, ToolDefinition, ToolError, ToolParameterDefinition, ToolParameterType,
    ToolRecovery, ToolTypeDetails,
};
use arko_ai::{Model, Provider};
use async_trait::async_trait;
use serde_json::Value;

use crate::agents::{Effort, ModelChoice};
use crate::billing::WorkerBilling;
use crate::chooser::Basis;
use crate::crew::{Crew, MCP_PARAM, SAVE_WORKER_PROFILE, SKILLS_PARAM, WORKER_OPTIONS};
use crate::handover::Handover;
use crate::inputs::Asker;
use crate::keys::Keys;
use crate::profiles::{self, Author, Place, Profile};
use crate::providers;
use crate::remote::Level;
use crate::ui::Stats;

/// What both tools read, meaning the crew (the profiles' places and the session's
/// worker settings), the keys, the plans' usage, whom to ask, and the
/// workers' handover sizes.
struct Context {
    crew: Arc<Crew>,
    keys: Arc<Keys>,
    stats: Arc<Mutex<Stats>>,
    asker: Arc<Asker>,
    handover: Arc<Handover>,
}

impl std::fmt::Debug for Context {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Context")
    }
}

/// The two tools, for the main agent.
pub fn tools(
    crew: Arc<Crew>,
    keys: Arc<Keys>,
    stats: Arc<Mutex<Stats>>,
    asker: Arc<Asker>,
    handover: Arc<Handover>,
) -> Vec<Arc<dyn Tool>> {
    let context = Arc::new(Context {
        crew,
        keys,
        stats,
        asker,
        handover,
    });
    vec![
        Arc::new(WorkerOptions(context.clone())),
        Arc::new(SaveWorkerProfile(context)),
    ]
}

fn text_parameter(name: &str, description: &str, required: bool) -> ToolParameterDefinition {
    ToolParameterDefinition {
        name: name.into(),
        description: description.into(),
        param_type: ToolParameterType::String,
        required,
        is_path: false,
        flag: None,
        default_value: None,
        enum_values: None,
    }
}

/// What the main agent reads when it can't use a tool.
fn refused(why: impl Into<String>) -> ToolError {
    ToolError::ExecutionFailed(why.into())
}

/// The text parameter `key`, trimmed. `None` when it is left out, null, or
/// blank. A value of another type is refused, so a wrong guess is not read
/// as the default.
fn optional_text<'a>(
    params: &'a HashMap<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, ToolError> {
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.trim()).filter(|value| !value.is_empty())),
        Some(_) => Err(refused(format!("{key} must be text"))),
    }
}

#[derive(Debug)]
struct WorkerOptions(Arc<Context>);

#[async_trait]
impl Tool for WorkerOptions {
    fn definition(&self) -> ToolDefinition {
        worker_options_definition()
    }

    fn recovery_mode(&self) -> ToolRecovery {
        ToolRecovery::Rerun
    }

    async fn execute(
        &self,
        _context: &TaskContext<'_>,
        params: HashMap<String, Value>,
    ) -> Result<String, ToolError> {
        let show = match optional_text(&params, "show")? {
            None | Some("all") => Show::All,
            Some("profiles") => Show::Profiles,
            Some("models") => Show::Models,
            Some(other) => {
                return Err(refused(format!(
                    "show is profiles, models or all, not {other}"
                )));
            }
        };
        let basis = self
            .0
            .crew
            .new_workers()
            .ok_or_else(|| refused("This session has no workers."))?
            .basis;
        let agy = basis.providers.antigravity.helper_command.is_some();
        if agy && show != Show::Profiles && !cfg!(test) {
            crate::antigravity::check_recent().await;
        }
        let (mut plans, antigravity_usage) = {
            let stats = crate::lock(&self.0.stats);
            (stats.plans.clone(), stats.antigravity_usage.clone())
        };
        let keys = self.0.keys.clone();
        let handover = self.0.handover.clone();
        // (Claude Code's login check may run a command.)
        let text = tokio::task::spawn_blocking(move || {
            for model in Model::list(Provider::Antigravity) {
                if let Some(usage) = antigravity_usage.for_model(&model.id) {
                    plans.insert(providers::model_name(&model), usage);
                }
            }
            options_text(
                &basis,
                show,
                &|model| {
                    if !agy && model.provider == Provider::Antigravity {
                        Some(crate::antigravity::UNSUPPORTED_HOST.to_string())
                    } else {
                        keys.needs(model)
                    }
                },
                &plans,
                &|model, configured| {
                    handover
                        .new_worker_at(model, Some(configured))
                        .unwrap_or(configured)
                },
            )
        })
        .await
        .map_err(|error| refused(format!("Couldn't list the options ({error})")))?;
        Ok(text)
    }
}

/// What `worker_options` lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Show {
    Profiles,
    Models,
    All,
}

/// The size a worker on a model hands over at, from the size its setup
/// gives it, as the session's runs go by it (with a workers' size the user
/// set, up to what the model leaves room for).
type HandoverOf<'a> = &'a dyn Fn(&Model, usize) -> usize;

/// The text `worker_options` gives, meaning the profiles in force, those that can't
/// be read, and the models usable now with those that aren't. `needs` says
/// what a model needs that the session doesn't have, `plans` is each
/// plan's latest usage, and `handover_of` gives the sizes the workers go by.
fn options_text(
    basis: &Basis,
    show: Show,
    needs: &dyn Fn(&Model) -> Option<String>,
    plans: &BTreeMap<String, String>,
    handover_of: HandoverOf,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    match basis.choice {
        ModelChoice::Agent => {}
        ModelChoice::Profiles => parts.push(
            "The user lets you start workers with a profile only (/worker-models profiles), so the models below are for reference. Leave out model and effort."
                .to_string(),
        ),
        ModelChoice::Session => parts.push(
            "The user has every worker run the session's worker model (/worker-models session), so start workers without a profile, model or effort."
                .to_string(),
        ),
    }
    if basis.choice != ModelChoice::Session {
        parts.push(crate::agents::billing_words(basis.billing).to_string());
    }
    if show != Show::Models {
        parts.push(profiles_text(basis, needs));
    }
    if show != Show::Profiles {
        parts.push(models_text(basis, needs, plans, handover_of));
    }
    parts.join("\n\n")
}

/// `sol, high effort`, or `the worker model` when the profile names none.
pub(crate) fn runs_text(model: Option<&str>, effort: Option<Effort>) -> String {
    let model = model.unwrap_or("the worker model");
    match effort {
        Some(effort) => format!("{model}, {effort} effort"),
        None => model.to_string(),
    }
}

/// The most profiles `worker_options` lists, and the most that can't be
/// read. A project's folder can hold any number of files, and the agent
/// reads this text each time it asks.
const MAX_PROFILES_LISTED: usize = 40;
const MAX_UNREADABLE_LISTED: usize = 10;

fn profiles_text(basis: &Basis, needs: &dyn Fn(&Model) -> Option<String>) -> String {
    let listed = profiles::list(&basis.roots);
    let worker = &basis.worker;
    let reasons = providers::resolve_model(&worker.model)
        .map_or(true, |model| !providers::efforts(&model).is_empty());
    let mut text = String::from("Worker profiles (pass one as start_agent's profile)\n");
    text.push_str(&format!(
        "- default · {} · the session's worker model (/model worker)",
        runs_text(Some(&worker.model), reasons.then_some(worker.effort))
    ));
    for found in listed.active.iter().take(MAX_PROFILES_LISTED) {
        let profile = &found.profile;
        let mut details = runs_text(profile.model.as_deref(), profile.effort);
        if profile.fast {
            details.push_str(", fast");
        }
        if let Some(cache) = profile.cache {
            details.push_str(&format!(", {} cache", cache.as_str()));
        }
        // A worker started with it starts workers unless the call says not.
        if profile.nested {
            details.push_str(", can start workers");
        }
        for phrase in
            crate::crew::narrowing_phrases(profile.skills.as_deref(), profile.mcp.as_deref())
        {
            details.push_str(&format!(", {phrase}"));
        }
        let place = if profile.made_by_agent() {
            format!("{}, made by you", found.place.name())
        } else {
            found.place.name().to_string()
        };
        text.push_str(&format!(
            "\n- {} ({place}) · {details} · {}",
            profile.name, profile.description
        ));
        let blocked = found.note.clone().or_else(|| {
            let model = providers::resolve_model(
                profile
                    .model
                    .as_deref()
                    .unwrap_or(basis.worker.model.as_str()),
            )
            .ok()?;
            if basis.billing == WorkerBilling::Plans
                && providers::plan_of(&model, basis.providers.openai_auth.get()).is_none()
            {
                return Some("billed per token".to_string());
            }
            profile.model.as_ref()?;
            needs(&model).map(|needs| format!("needs {needs}"))
        });
        if let Some(blocked) = blocked {
            text.push_str(&format!(" · can't start yet, {blocked}"));
        }
    }
    if listed.active.len() > MAX_PROFILES_LISTED {
        text.push_str(&format!(
            "\n- and {} more, which start_agent takes by name",
            listed.active.len() - MAX_PROFILES_LISTED
        ));
    }
    if !listed.unreadable.is_empty() {
        text.push_str("\nCan't be read");
        for problem in listed.unreadable.iter().take(MAX_UNREADABLE_LISTED) {
            text.push_str(&format!(
                "\n- {} ({}) · {}",
                problem.name,
                problem.place.name(),
                problem.reason
            ));
        }
        if listed.unreadable.len() > MAX_UNREADABLE_LISTED {
            text.push_str(&format!(
                "\n- and {} more",
                listed.unreadable.len() - MAX_UNREADABLE_LISTED
            ));
        }
    }
    text
}

/// The efforts a model takes as a range, such as `low to max`.
fn efforts_range(model: &Model) -> String {
    const ORDER: [Effort; 5] = [
        Effort::Low,
        Effort::Medium,
        Effort::High,
        Effort::Xhigh,
        Effort::Max,
    ];
    let takes = providers::efforts(model);
    let place = |effort: &Effort| ORDER.iter().position(|other| other == effort).unwrap_or(0);
    match takes.as_slice() {
        [] => "no effort".to_string(),
        [one] => one.to_string(),
        [first, .., last]
            if takes
                .windows(2)
                .all(|pair| place(&pair[1]) == place(&pair[0]) + 1) =>
        {
            format!("{first} to {last}")
        }
        _ => takes
            .iter()
            .map(Effort::to_string)
            .collect::<Vec<_>>()
            .join(", "),
    }
}

fn model_line(
    model: &Model,
    alias: &str,
    basis: &Basis,
    plans: &BTreeMap<String, String>,
    handover_of: HandoverOf,
) -> String {
    let name = if alias.is_empty() {
        providers::model_name(model)
    } else {
        alias.to_string()
    };
    let chatgpt = model.provider == Provider::OpenAI
        && basis.providers.openai_auth.get() == Some(providers::OpenAiAuth::ChatGpt);
    let plan = |key: &str| {
        let usage = if model.provider == Provider::Antigravity {
            plans
                .get(&providers::model_name(model))
                .map_or_else(|| key.to_string(), |figures| format!("{key} {figures}"))
        } else {
            plans.get(key).cloned().unwrap_or_else(|| key.to_string())
        };
        format!("{usage}, shared with the user's own use")
    };
    let cost = match providers::plan_of(model, basis.providers.openai_auth.get()) {
        Some(name) => plan(name),
        None => crate::billing::api_label(model),
    };
    // What a worker started on it now hands over at.
    let configured = crate::chooser::handover_for(basis, model).unwrap_or(basis.handover_at);
    let mut handover = format!(
        "hands over at {}",
        crate::handover::shown(handover_of(model, configured))
    );
    if model.provider == Provider::ClaudeCode && basis.cc_compact {
        handover.push_str(", Claude Code compacts");
    }
    let mut line = format!(
        "- {name} · efforts {} · {cost} · {handover}",
        efforts_range(model)
    );
    if model.provider == Provider::ClaudeCode {
        line.push_str(" · cache short (5m) or long (1h, when you choose none on a Claude plan)");
    } else if providers::takes_long_cache(model, basis.providers.openai_auth.get()) {
        let choice = providers::CacheChoice::of(model);
        line.push_str(&format!(
            " · cache short ({}) or long ({}, {} the input price to write)",
            choice.short, choice.long, choice.long_write
        ));
    } else if chatgpt {
        line.push_str(" · cache 30m, fixed");
    }
    line
}

fn models_text(
    basis: &Basis,
    needs: &dyn Fn(&Model) -> Option<String>,
    plans: &BTreeMap<String, String>,
    handover_of: HandoverOf,
) -> String {
    let menu = providers::model_menu(
        |sample| {
            providers::resolve_model(sample)
                .ok()
                .and_then(|model| needs(&model))
        },
        basis.providers.openai_auth.get(),
        &[basis.worker.model.as_str()],
        &[],
    );
    let mut usable = String::from(
        "Models usable now (the plan that pays, or API and the price per million input and output tokens, and the size where a worker hands over to a fresh conversation)",
    );
    let mut unusable = String::new();
    for group in &menu {
        if let Some(missing) = &group.needs {
            let names: Vec<String> = group
                .models
                .iter()
                .map(|(model, alias)| {
                    if alias.is_empty() {
                        model.clone()
                    } else {
                        alias.to_string()
                    }
                })
                .collect();
            if missing.starts_with(crate::antigravity::CHECK_FAILED)
                || missing == crate::antigravity::UNSUPPORTED_HOST
            {
                unusable.push_str(&format!("\n- {} · {missing}", names.join(", ")));
                continue;
            }
            let how = match missing.as_str() {
                "Claude Code signed in" => "The user signs in with `claude auth login`.",
                "Claude Code installed" => "The user installs Claude Code.",
                "Claude Code updated" => "The user updates it with `claude update`.",
                providers::CHATGPT_LOGIN => {
                    "The user signs in to Codex with `codex login` and adds the login with /chatgpt add."
                }
                _ => crate::antigravity::action(missing).unwrap_or("The user adds it with /keys."),
            };
            unusable.push_str(&format!(
                "\n- {} · needs {missing}. {how}",
                names.join(", ")
            ));
            continue;
        }
        for (model, alias) in &group.models {
            let Ok(resolved) = providers::resolve_model(model) else {
                continue;
            };
            usable.push('\n');
            usable.push_str(&model_line(&resolved, alias, basis, plans, handover_of));
            if resolved.provider == Provider::OpenRouter {
                let unknown = handover_of(
                    &Model::openrouter("<slug>"),
                    providers::UNKNOWN_LIMIT_HANDOVER,
                );
                usable.push_str(&format!(
                    "\n- openrouter:<slug> · any model OpenRouter serves · API · hands over at {} unless Arko knows its limit",
                    crate::handover::shown(unknown)
                ));
            }
        }
    }
    if !unusable.is_empty() {
        usable.push_str("\nNot usable now");
        usable.push_str(&unusable);
    }
    usable
}

#[derive(Debug)]
struct SaveWorkerProfile(Arc<Context>);

impl SaveWorkerProfile {
    /// The profile the call describes, checked.
    fn profile_of(params: &HashMap<String, Value>) -> Result<Profile, ToolError> {
        let text = |name: &str| -> Result<Option<String>, ToolError> {
            match params.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(value)) => {
                    Ok(Some(value.trim().to_string()).filter(|value| !value.is_empty()))
                }
                Some(_) => Err(refused(format!("{name} must be text"))),
            }
        };
        let name = text("name")?.ok_or_else(|| refused("Give the profile a name."))?;
        let description = text("description")?.ok_or_else(|| {
            refused("A profile needs a description, one line saying what it is for.")
        })?;
        let mut profile = Profile::new(name, description);
        profile.model = text("model")?;
        profile.instructions = text("instructions")?.unwrap_or_default();
        if let Some(effort) = text("effort")? {
            profile.effort = Some(providers::parse_effort(&effort).map_err(refused)?);
        }
        for (key, names) in [
            (SKILLS_PARAM, &mut profile.skills),
            (MCP_PARAM, &mut profile.mcp),
        ] {
            if let Some(asked) = text(key)? {
                *names = crate::crew::names_asked(&asked)
                    .map_err(|why| refused(format!("{key} {why}")))?;
            }
        }
        profile.check().map_err(|why| {
            // A model Arko doesn't know is told where the right ones are.
            let unknown = profile
                .model
                .as_deref()
                .is_some_and(|model| providers::resolve_model(model).is_err());
            if unknown && profile.model_problem().as_deref() == Some(why.as_str()) {
                refused(format!("{why} worker_options lists the models usable now."))
            } else {
                refused(why)
            }
        })?;
        Ok(profile)
    }
}

/// What the credential check says, as a warning for the agent, which says workers on
/// the profile's model can't start until the user has done it.
fn needs_warning(needs: &str) -> String {
    if needs.starts_with(crate::antigravity::CHECK_FAILED)
        || needs == crate::antigravity::UNSUPPORTED_HOST
    {
        return format!(" {needs}");
    }
    if let Some(action) = crate::antigravity::action(needs) {
        return format!(" Workers can't start on it. {action}");
    }
    match needs {
        "Claude Code signed in" => " Workers on it can't start until the user signs in to Claude Code with `claude auth login`.".to_string(),
        "Claude Code installed" => " Workers on it can't start until the user installs Claude Code.".to_string(),
        "Claude Code updated" => " Workers on it can't start until the user updates Claude Code with `claude update`.".to_string(),
        providers::CHATGPT_LOGIN => " Workers on it can't start until the user signs in to Codex with `codex login` and adds the login with /chatgpt add.".to_string(),
        key => format!(" Workers on it can't start until the user adds {key} with /keys."),
    }
}

#[async_trait]
impl Tool for SaveWorkerProfile {
    fn definition(&self) -> ToolDefinition {
        save_worker_profile_definition()
    }

    /// The call waits for the user's answer, which no time limit cuts short.
    fn uses_host_timeout(&self) -> bool {
        false
    }

    async fn execute(
        &self,
        context: &TaskContext<'_>,
        params: HashMap<String, Value>,
    ) -> Result<String, ToolError> {
        let new = self
            .0
            .crew
            .new_workers()
            .ok_or_else(|| refused("This session has no workers."))?;
        let basis = new.basis;
        match basis.choice {
            ModelChoice::Agent => {}
            ModelChoice::Profiles => {
                return Err(refused(
                    "The user keeps the worker profiles themselves (/worker-models profiles). Tell them the setup you want, and they can save it with /profiles add.",
                ));
            }
            ModelChoice::Session => {
                return Err(refused(
                    "The user has every worker run the session's worker model (/worker-models session), so a profile has no use here. Don't save one.",
                ));
            }
        }
        // Checked before the user is asked, so they are never asked about a
        // profile that can't work.
        let profile = Self::profile_of(&params)?;
        crate::chooser::check_profile_names(&basis, &profile, &self.0.crew.mcp_servers())
            .map_err(refused)?;
        let place = match optional_text(&params, "scope")? {
            None => Place::Project,
            Some(scope) => Place::parse(scope).ok_or_else(|| {
                refused(format!("scope is session, project or user, not {scope}"))
            })?,
        };
        // A profile with an effort and no model runs on the session's worker
        // model, so the effort has to suit that one.
        if profile.model.is_none()
            && let Some(effort) = profile.effort
            && let Ok(model) = providers::resolve_model(&basis.worker.model)
            && let takes = providers::efforts(&model)
            && !takes.is_empty()
            && !takes.contains(&effort)
        {
            return Err(refused(format!(
                "{} takes {} effort, not {effort}, and a profile with no model runs on it. Give the profile a model, or an effort that {} takes.",
                providers::model_name(&model),
                providers::efforts_text(&model),
                providers::model_name(&model)
            )));
        }
        // Under Plans only, a profile on a model billed per token couldn't
        // start a worker.
        if basis.billing == WorkerBilling::Plans
            && let Ok(model) = providers::resolve_model(
                profile
                    .model
                    .as_deref()
                    .unwrap_or(basis.worker.model.as_str()),
            )
            && providers::plan_of(&model, basis.providers.openai_auth.get()).is_none()
        {
            return Err(refused(format!(
                "The user lets workers run only on their plans (/worker-billing plans), and {} is billed per token, so a worker couldn't start with this profile. Give it a model on the user's plans, which worker_options lists.",
                providers::model_name(&model)
            )));
        }
        profiles::check_agent_save(&basis.roots, &profile.name).map_err(refused)?;
        // A project that is a general folder reaches every session started
        // there.
        let general = (place == Place::Project)
            .then(|| basis.roots.general_folder())
            .flatten();
        let reach = match &general {
            Some(folder) => format!("every session started in {folder}"),
            None => place.reach().to_string(),
        };
        let mut place = place;
        // What the user wrote beside their approval, for the agent.
        let mut approved_with = None;
        if profiles::needs_approval(&basis.roots, place, &profile.name) {
            let approvals = &self.0.asker.approvals;
            if !approvals.can_answer() {
                return Err(refused(
                    "No one can approve it in this session. Save it for the session, or tell the user the setup you want.",
                ));
            }
            use crate::approvals::{Answer, Approval};
            let answer = approvals
                .request(
                    context,
                    Approval::Profile(profiles::approval_in(&profile, place, general.clone())),
                )
                .await;
            match answer {
                Answer::Approved { words, option } => {
                    approved_with = words;
                    // ("Only for this session", on a general folder's card.)
                    if option {
                        place = Place::Session;
                    }
                }
                Answer::Woken { note } => {
                    return Ok(Answer::woken_message(
                        note,
                        &format!("save {}", profile.name),
                        "it wasn't saved",
                        "call save_worker_profile again",
                    ));
                }
                Answer::Unanswered => {
                    return Ok(format!(
                        "The user didn't answer, so {} wasn't saved.",
                        profile.name
                    ));
                }
                Answer::Rejected { words: None } => {
                    return Ok(format!(
                        "The user chose not to save {} for {reach}, so don't ask again unless they want it. You may save it for this session with scope session.",
                        profile.name,
                    ));
                }
                Answer::Rejected { words: Some(said) } => {
                    self.0.crew.notice(Level::Info, "Not saved.");
                    return Ok(format!(
                        "The user didn't save {} for {reach} and wrote \"{}\". If those words ask for changes to the profile, make them and call save_worker_profile again, which shows them the changed profile. If they don't (a new request, or words about something else), they are a message to you, not changes. Respond to it, call save_worker_profile again with the same profile, and end with a short reminder that it is still waiting for their decision.",
                        profile.name,
                        said.trim()
                    ));
                }
            }
        }
        let saved =
            profiles::save(&basis.roots, place, &profile, Author::Agent).map_err(refused)?;
        let mut notice = format!(
            "The main agent saved the worker profile {} for {}.",
            profile.name,
            if place == Place::Session {
                place.reach()
            } else {
                &reach
            }
        );
        if place != Place::Session {
            notice = format!("{notice} It is in {}.", saved.file.display());
        }
        // (An older copy left stays listed after the new one.)
        let left = saved.left.as_ref().map(|old| {
            format!(
                " Arko left the older copy in {}, since it reaches that folder through a link or the file changed.",
                old.display()
            )
        });
        if let Some(left) = &left {
            notice.push_str(left);
        }
        self.0.crew.notice(Level::Info, &notice);
        let kept = match place {
            Place::Session if general.is_some() => {
                "for this session only, as the user chose".to_string()
            }
            Place::Session => "for this session".to_string(),
            Place::Project if general.is_some() => format!("for {reach}"),
            Place::Project => "for this project".to_string(),
            Place::Repository => "for this repository".to_string(),
            Place::User => "in the user's Arko folder, for every project".to_string(),
        };
        let mut result = format!(
            "Saved the worker profile {} {kept}. start_agent takes it by name.",
            profile.name
        );
        if let Some(nearer) = saved.hidden_by {
            result.push_str(&format!(
                " A profile of the same name for {} comes first, so start_agent takes that one instead.",
                nearer.reach()
            ));
        }
        if let Some(left) = &left {
            result.push_str(left);
        }
        let model = providers::resolve_model(
            profile
                .model
                .as_deref()
                .unwrap_or(basis.worker.model.as_str()),
        );
        if let Some(needs) = model.ok().and_then(|model| self.0.keys.needs(&model)) {
            result.push_str(&needs_warning(&needs));
        }
        if let Some(words) = approved_with {
            result.push_str(&format!(
                " The user approved it and wrote \"{}\". Act on what they wrote.",
                words.trim()
            ));
        }
        Ok(result)
    }
}

/// The definitions of the tools, which don't depend on the session, meaning what a
/// conversation saved with them was offered, for a session without workers.
pub fn definitions() -> Vec<ToolDefinition> {
    vec![
        worker_options_definition(),
        save_worker_profile_definition(),
    ]
}

/// The definition of `WorkerOptions`'s tool.
fn worker_options_definition() -> ToolDefinition {
    ToolDefinition {
        name: WORKER_OPTIONS.into(),
        description: "Lists the worker profiles and the models usable now, with their efforts, prices and handover sizes.".into(),
        output_based_example: None,
        parameters: vec![
            text_parameter("show", "profiles, models or all (default all).", false)
                .with_enum(["profiles", "models", "all"]),
        ],
        parallel_safe: true,
        read_only: true,
        tool_type_details: ToolTypeDetails::DeveloperDefined,
        raw_json_schema_override: None,
    }
}

/// The definition of `SaveWorkerProfile`'s tool.
fn save_worker_profile_definition() -> ToolDefinition {
    ToolDefinition {
        name: SAVE_WORKER_PROFILE.into(),
        description: "Saves a worker profile for start_agent. The user approves project and user profiles, except a project profile in a git-ignored folder.".into(),
        output_based_example: None,
        parameters: vec![
            text_parameter(
                "name",
                "Lowercase letters, digits and hyphens, up to 32 characters, such as 3d-judge.",
                true,
            ),
            text_parameter(
                "description",
                "One line, up to 120 characters, saying what the profile is for.",
                true,
            ),
            text_parameter(
                "model",
                "A model as start_agent takes it. Omit for the session's worker model.",
                false,
            ),
            text_parameter(
                "effort",
                "low, medium, high, xhigh or max, as the model takes it.",
                false,
            )
            .with_enum(["low", "medium", "high", "xhigh", "max"]),
            text_parameter(
                "instructions",
                "Standing instructions for workers with this profile, up to 4000 characters. Per-run work goes in start_agent's task.",
                false,
            ),
            text_parameter(
                SKILLS_PARAM,
                "Comma-separated skill names from your own, or none. Omit to inherit the starter's.",
                false,
            ),
            text_parameter(
                MCP_PARAM,
                "Comma-separated MCP server names from your own, or none. Omit to inherit the starter's.",
                false,
            ),
            text_parameter(
                "scope",
                "project (default, kept with the project), session (this session only), or user (every project).",
                false,
            )
            .with_enum(["project", "session", "user"]),
        ],
        // Several saves of one response ask the user in one card.
        parallel_safe: true,
        read_only: false,
        tool_type_details: ToolTypeDetails::DeveloperDefined,
        raw_json_schema_override: None,
    }
}

#[cfg(test)]
mod tests;
