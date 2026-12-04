//! Choosing a worker's setup as it starts. The call to `start_agent`
//! (`profile`, `model` and `effort`, and `cache`), the profile it names and
//! the session's worker model decide the worker's model, effort, prompt
//! cache, handover size and standing instructions, and the session's
//! `worker_models` setting says what the main agent may choose.
//!
//! For each of the model, the effort and the cache, a value in the call
//! wins, else the profile's, else the session's. The session's are the
//! worker model `/model worker` sets and its cache. An effort that the
//! chosen model doesn't take is refused and not changed, so the main agent
//! isn't told something other than what ran. Only an effort the call or the
//! profile's own model gave is held to that. One that comes from further
//! away (the session's, or a profile's with the call choosing another model)
//! becomes the nearest effort the model takes, as `/model worker MODEL`
//! does.
//!
//! Fast mode is on when the worker runs the session's own worker model and
//! the session has fast mode on, with a profile or without one, and for a
//! profile that says `fast: true`. A worker on another model is a deliberate
//! setup, so it is not fast unless its profile says so, because fast mode
//! costs more.
//!
//! The call's `skills` and `mcp` (or the profile's) narrow what the worker
//! has to the names its starter can give, as [`narrowing`] says.
//!
//! The start hook ([`crate::crew`]) picks the model and reads the profile once.
//! It records the finished setup with the run.

use std::collections::BTreeMap;

use arko_agents::mcp::{MCP_TOOL_NAME, ServerFacts};
use arko_ai::Model;
use arko_workflows::subagents::StartRequest;
use serde_json::Value;

mod narrowing;
pub use narrowing::{Available, check_profile_names};

use crate::agents::{self, Effort, ModelChoice, ModelSettings};
use crate::billing::WorkerBilling;
use crate::crew::{
    CACHE_PARAM, EFFORT_PARAM, MCP_PARAM, MODEL_PARAM, NESTED_PARAM, NESTED_TOOL_NAMES,
    PROFILE_PARAM, Refuse, SKILLS_PARAM, WorkerSetup,
};
use crate::profiles::{self, Cache, Found};
use crate::providers;

/// What a worker's setup is chosen from, meaning the session's settings as they
/// are now. The harness gives the crew a new one whenever they change.
#[derive(Debug, Clone)]
pub struct Basis {
    /// Where the profiles are.
    pub roots: profiles::Roots,
    /// The session's worker model, which a start with no choice runs.
    pub worker: ModelSettings,
    /// How the session reaches OpenAI models, and how Claude Code runs.
    pub providers: providers::Setup,
    /// The models are asked for the text of their thinking.
    pub thinking_text: bool,
    /// Claude Code compacts the conversation at the handover size.
    pub cc_compact: bool,
    /// The handover size when the model's settings give none.
    pub handover_at: usize,
    /// Which tool mode new workers start with.
    pub tools: crate::code_mode::Tools,
    /// Who picks a worker's model.
    pub choice: ModelChoice,
    /// How many levels of workers the session allows (`/worker-depth`).
    pub worker_depth: u32,
    /// Whether a worker may run on a model billed per token
    /// (`/worker-billing`), and the daily API budget (`/api-budget`). The
    /// start hook holds each start to them ([`crate::billing::gate`]).
    pub billing: WorkerBilling,
    pub api_budget: Option<f64>,
    /// The skills and MCP servers the session's agents have, which a start
    /// can narrow a worker's to.
    pub available: Available,
}

/// The profile a start names. The built-in `default` is the session's worker
/// model.
pub const DEFAULT_PROFILE: &str = "default";

/// Where in the tree of workers a start happens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Family {
    /// How deep the new worker is, 1 for a worker of the main agent and 2
    /// for a worker of that worker.
    pub depth: u32,
}

impl Family {
    /// A start by the main agent.
    pub const MAIN: Self = Self { depth: 1 };
}

/// What a call to `start_agent` asks for.
#[derive(Debug, Default, PartialEq)]
struct Call {
    profile: Option<String>,
    model: Option<String>,
    effort: Option<String>,
    cache: Option<String>,
    nested: Option<bool>,
    /// The names of the skills and MCP servers asked for (none means left out).
    skills: Option<Vec<String>>,
    mcp: Option<Vec<String>>,
}

impl Call {
    fn of(parameters: &BTreeMap<String, Value>) -> Result<Self, String> {
        let text = |name: &str| -> Result<Option<String>, String> {
            match parameters.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(value)) => {
                    Ok(Some(value.trim().to_string()).filter(|value| !value.is_empty()))
                }
                Some(_) => Err(format!("{name} must be text")),
            }
        };
        // Names as text, or as a list when the model sends one.
        let names = |name: &str| -> Result<Option<Vec<String>>, String> {
            let text = match parameters.get(name) {
                None | Some(Value::Null) => return Ok(None),
                Some(Value::String(value)) => value.clone(),
                Some(list @ Value::Array(_)) => list.to_string(),
                Some(_) => return Err(format!("{name} must be text")),
            };
            crate::crew::names_asked(&text).map_err(|why| format!("{name} {why}"))
        };
        Ok(Self {
            skills: names(SKILLS_PARAM)?,
            mcp: names(MCP_PARAM)?,
            profile: text(PROFILE_PARAM)?,
            model: text(MODEL_PARAM)?,
            effort: text(EFFORT_PARAM)?,
            cache: text(CACHE_PARAM)?,
            nested: match parameters.get(NESTED_PARAM) {
                None | Some(Value::Null) => None,
                Some(Value::Bool(nested)) => Some(*nested),
                Some(_) => return Err(format!("{NESTED_PARAM} must be true or false")),
            },
        })
    }
}

/// The setup of the worker `request` starts when the main agent starts it,
/// or why it can't start.
#[cfg(test)]
pub fn choose(
    basis: &Basis,
    request: &StartRequest,
    refuse: Option<&Refuse>,
) -> Result<WorkerSetup, String> {
    choose_in(basis, request, refuse, Family::MAIN, None, &[])
}

/// The setup of the worker `request` starts at `family`, or why it can't
/// start. `starter` is the setup recorded for the worker that starts it, none
/// for the main agent and for a worker with no record. `servers` are the
/// session's MCP servers now.
#[cfg(test)]
fn choose_in(
    basis: &Basis,
    request: &StartRequest,
    refuse: Option<&Refuse>,
    family: Family,
    starter: Option<&WorkerSetup>,
    servers: &[ServerFacts],
) -> Result<WorkerSetup, String> {
    select(basis, request, family)?.finish(basis, refuse, starter, servers)
}

/// The model and profile chosen before checking that the model can start.
pub(crate) struct Selection {
    pub model: Model,
    found: Option<Found>,
    call: Call,
    family: Family,
    may_nest: bool,
}

impl Selection {
    pub(crate) fn finish(
        self,
        basis: &Basis,
        refuse: Option<&Refuse>,
        starter: Option<&WorkerSetup>,
        servers: &[ServerFacts],
    ) -> Result<WorkerSetup, String> {
        let family = self.family;
        to_starter(family, finish_choice(self, basis, refuse, starter, servers))
    }
}

pub(crate) fn select(
    basis: &Basis,
    request: &StartRequest,
    family: Family,
) -> Result<Selection, String> {
    to_starter(family, select_for(basis, request, family))
}

fn to_starter<T>(family: Family, choice: Result<T, String>) -> Result<T, String> {
    if family.depth > 1 {
        choice.map_err(|why| for_a_worker(&why))
    } else {
        choice
    }
}

/// A refusal as a worker reads it. A worker that starts workers has no
/// `worker_options` and can't ask the user, so the texts that send the main
/// agent there, or to the user, send it to its lead instead.
pub(crate) fn for_a_worker(why: &str) -> String {
    why.replace(
        ", or choose a model that worker_options lists as usable now.",
        ", or ask your lead which model to use.",
    )
    .replace(
        " worker_options lists the models usable now.",
        " Ask your lead which model to use.",
    )
    .replace(
        " worker_options lists the profiles.",
        " Ask your lead which profile to use.",
    )
    .replace(
        " worker_options lists them.",
        " Ask your lead which one to use.",
    )
    .replace(
        ", or use a profile worker_options lists.",
        ", or use another profile.",
    )
    .replace(
        ", or ask the user to allow more levels.",
        ", or tell your lead you need more levels.",
    )
    .replace("Ask the user to ", "Tell your lead to ask the user to ")
}

fn select_for(basis: &Basis, request: &StartRequest, family: Family) -> Result<Selection, String> {
    let call = Call::of(&request.parameters)?;
    // A worker starts workers only as deep as the user allows.
    if family.depth > 1 {
        let level = family.depth - 1;
        if level >= basis.worker_depth {
            return Err(format!(
                "Workers can't start workers here. The user allows {} of workers (/worker-depth), and you are at level {level}. Do the work yourself, or tell your lead what you need.",
                levels(basis.worker_depth)
            ));
        }
    }
    // Whether the new worker is told to start workers of its own, and may.
    let may_nest = family.depth < basis.worker_depth && basis.choice != ModelChoice::Session;
    if call.nested == Some(true) && !may_nest {
        return Err(if basis.choice == ModelChoice::Session {
            "The user has every worker run the session's worker model (/worker-models session), and no worker starts workers then. Start the worker without nested.".to_string()
        } else {
            format!(
                "The worker would be at level {}, where it can't start workers of its own, because the user allows {} of workers (/worker-depth). Start it without nested, or ask the user to allow more levels.",
                family.depth,
                levels(basis.worker_depth)
            )
        });
    }
    let named = call
        .profile
        .as_deref()
        .filter(|name| !name.eq_ignore_ascii_case(DEFAULT_PROFILE));
    match basis.choice {
        ModelChoice::Agent => {}
        ModelChoice::Profiles => {
            if call.model.is_some() || call.effort.is_some() {
                return Err("The user lets you start workers with a profile only (/worker-models profiles), so choose a profile and leave out model and effort. worker_options lists the profiles.".to_string());
            }
        }
        ModelChoice::Session => {
            if named.is_some() || call.model.is_some() || call.effort.is_some() {
                return Err("The user has every worker run the session's worker model (/worker-models session), so start the worker without a profile, model or effort.".to_string());
            }
        }
    }
    let found = named.map(|name| profile(basis, name)).transpose()?;
    let profile = found.as_ref().map(|found| &found.profile);
    let profile_name = profile.map(|profile| profile.name.as_str());

    // The model is the call's, else the profile's, else the session's.
    let (model_text, from_profile) = match (&call.model, profile.and_then(|p| p.model.as_ref())) {
        (Some(text), _) => (text.clone(), false),
        (None, Some(text)) => (text.clone(), true),
        (None, None) => (basis.worker.model.clone(), false),
    };
    let model = providers::resolve_model(&model_text).map_err(|why| {
        // (Without the aliases, since worker_options lists the models to use.)
        let why = providers::briefly(&why);
        match profile_name {
            Some(name) if from_profile => format!(
                "The profile `{name}` can't start a worker. {why} worker_options lists the models usable now."
            ),
            _ => format!("{why} worker_options lists the models usable now."),
        }
    })?;
    if model.provider == arko_ai::Provider::Antigravity
        && basis.providers.antigravity.helper_command.is_none()
    {
        return Err(crate::antigravity::UNSUPPORTED_HOST.to_string());
    }
    Ok(Selection {
        model,
        found,
        call,
        family,
        may_nest,
    })
}

fn finish_choice(
    choice: Selection,
    basis: &Basis,
    refuse: Option<&Refuse>,
    starter: Option<&WorkerSetup>,
    servers: &[ServerFacts],
) -> Result<WorkerSetup, String> {
    let Selection {
        model,
        found,
        call,
        family,
        may_nest,
    } = choice;
    let profile = found.as_ref().map(|found| &found.profile);
    let profile_name = profile.map(|profile| profile.name.as_str());
    let model_name = providers::model_name(&model);
    let same_model = providers::resolve_model(&basis.worker.model)
        .is_ok_and(|session| providers::model_name(&session) == model_name);

    // Credentials come first, because a model that can't start needs no more said
    // about its effort.
    if let Some(why) = refuse.and_then(|refuse| crate::blocking(|| refuse(&model))) {
        return Err(why);
    }

    let effort = effort_for(basis, &call, profile, &model, same_model)?;
    let fast = profile.is_some_and(|profile| profile.fast) || (same_model && basis.worker.fast);
    let cache_choice = cache_for(&call, profile)?;
    let long_cache = cache_choice.unwrap_or(basis.worker.cache_1h);
    let worker = ModelSettings {
        model: model_name,
        effort,
        fast,
        cache_1h: long_cache
            && providers::takes_long_cache(&model, basis.providers.openai_auth.get()),
        handover_at: handover_for(basis, &model),
    };
    // Fast mode is checked as the settings are built, so a model without it
    // says so.
    let mut setup = agents::worker_setup(
        &worker,
        &basis.providers,
        basis.thinking_text,
        basis.handover_at,
        basis.cc_compact,
        (&basis.available.builtin_skills, &basis.available.skill_load),
    )
    .map_err(|why| match profile_name {
        Some(name) if fast => format!("The profile `{name}` asks for fast mode. {why}"),
        _ => why,
    })?;
    setup.tools = Some(basis.tools);

    // Claude Code has its own cache unless the short one is asked for
    // outright.
    if cache_choice == Some(false) {
        providers::ask_short_cache(&model, &mut setup.llm_config.generation_config);
    }

    // What goes into the run's first message, meaning the profile's instructions,
    // what it needs to know to start workers of its own, and the extra
    // rules for a small model when the registered worker (the session's)
    // didn't get them.
    let nests = may_nest
        && call
            .nested
            .or(profile.map(|profile| profile.nested))
            .unwrap_or(false);
    let mut context: Vec<String> = Vec::new();
    if let Some(profile) = profile
        && !profile.instructions.trim().is_empty()
    {
        context.push(format!(
            "# Your profile ({})\n{}",
            profile.name,
            profile.instructions.trim()
        ));
    }
    if nests {
        context.push(agents::NESTED_INSTRUCTIONS.trim().to_string());
        setup.tools_added = NESTED_TOOL_NAMES
            .iter()
            .map(|name| name.to_string())
            .collect();
    }
    setup.context_added = (!context.is_empty()).then(|| context.join("\n\n"));
    setup.profile = profile_name.map(str::to_string);
    setup.effort = (!takes_none(&model)).then_some(effort);
    // The skills and servers it gets come last, so a model or a billing
    // refusal is said before names are.
    let narrowed = narrowing::narrow(basis, &call, profile, starter, family.depth > 1, servers)?;
    setup.skills = narrowed.skills;
    setup.mcp = narrowed.mcp;
    setup.left_out = narrowed.left_out;
    // The bridge tool is offered to a worker that reaches a server now.
    if narrowing::reaches_a_server(&setup.mcp, servers) {
        setup.tools_added.push(MCP_TOOL_NAME.to_string());
    }
    Ok(setup)
}

/// The size a worker on `model` is set up to hand over at, meaning the session's
/// worker model's own size, else `model`'s default on the session's way to
/// OpenAI. `None` leaves it to the session's (`Basis::handover_at`). A
/// workers' size the user sets goes in its place as the worker runs
/// ([`crate::handover::Handover::worker_at`]).
pub(crate) fn handover_for(basis: &Basis, model: &Model) -> Option<usize> {
    let name = providers::model_name(model);
    let same_model = providers::resolve_model(&basis.worker.model)
        .is_ok_and(|session| providers::model_name(&session) == name);
    match same_model {
        true => basis.worker.handover_at,
        false => Some(agents::configured_handover(
            model,
            basis.providers.openai_auth.get(),
        )),
    }
}

/// "1 level" or "3 levels".
fn levels(count: u32) -> String {
    crate::remote::plural(count, "level", "levels")
}

/// The profiles in force as the main agent's instructions name them, meaning each
/// name (a valid one, nothing a file could make up) with the model it names
/// when Arko knows that model.
pub fn named_profiles(roots: &profiles::Roots) -> Vec<agents::ProfileName> {
    profiles::list(roots)
        .active
        .into_iter()
        .map(|found| agents::ProfileName {
            model: found.profile.model.filter(|model| {
                // Only what a model's name is made of, so a file's own
                // text can't reach the agent's instructions this way.
                model.chars().count() <= 40
                    && model.chars().all(|c| {
                        c.is_ascii_alphanumeric()
                            || matches!(c, '.' | '_' | ':' | '/' | '~' | '+' | '-')
                    })
                    && providers::resolve_model(model).is_ok()
            }),
            name: found.profile.name,
        })
        .collect()
}

/// The models on the user's plans that a worker can start on now (as
/// `start_agent` takes them), for a refusal of one billed per token.
/// `refuse` says why a model can't start (Claude Code isn't signed in).
pub(crate) fn plan_models(basis: &Basis, refuse: Option<&Refuse>) -> Vec<String> {
    let auth = basis.providers.openai_auth.get();
    let unusable = |sample: &str| {
        let model = providers::resolve_model(sample).ok()?;
        refuse.and_then(|refuse| crate::blocking(|| refuse(&model)))
    };
    providers::model_menu(unusable, auth, &[], &[])
        .into_iter()
        .filter(|group| group.needs.is_none())
        .flat_map(|group| group.models)
        .filter(|(name, _)| {
            // (Claude Mythos needs access few accounts have.)
            providers::model_note(name).is_none()
                && providers::resolve_model(name).is_ok_and(|model| {
                    (model.provider != arko_ai::Provider::Antigravity
                        || basis.providers.antigravity.helper_command.is_some())
                        && providers::plan_of(&model, auth).is_some()
                })
        })
        .map(|(name, alias)| {
            if alias.is_empty() {
                name
            } else {
                alias.to_string()
            }
        })
        .collect()
}

/// The profile `name`, or what the main agent is told about it.
fn profile(basis: &Basis, name: &str) -> Result<Found, String> {
    profiles::read(&basis.roots, name).map_err(|error| match error {
        profiles::ReadError::Missing => format!(
            "There is no worker profile `{name}`. The profiles are {}. worker_options lists them.",
            names(basis)
        ),
        profiles::ReadError::BadName(why) => {
            format!("{why} The profiles are {}.", names(basis))
        }
        profiles::ReadError::Unreadable(problem) => format!(
            "The worker profile `{name}` can't be used ({}, {}). Ask the user to fix the file, or use a profile worker_options lists.",
            problem.file.display(),
            problem.reason
        ),
    })
}

/// The names of the profiles in force, with `default`, as a sentence's list.
/// The first [`MAX_NAMED`] of them when there are many.
pub fn names(basis: &Basis) -> String {
    let mut names = vec![DEFAULT_PROFILE.to_string()];
    let listed = profiles::list(&basis.roots).active;
    let more = listed.len().saturating_sub(MAX_NAMED);
    names.extend(
        listed
            .into_iter()
            .take(MAX_NAMED)
            .map(|found| found.profile.name),
    );
    if more > 0 {
        return format!("{}, and {more} more", names.join(", "));
    }
    crate::and_list(&names)
}

/// The most profile names a refusal lists.
const MAX_NAMED: usize = 20;

/// Whether `model` doesn't reason, so takes no effort.
fn takes_none(model: &Model) -> bool {
    providers::efforts(model).is_empty()
}

/// The effort is the call's, else the profile's, else the session's. The
/// call's and the profile's own are held to what the model takes. The
/// session's stays as it is on the session's own worker model, whatever the
/// model takes, as the registered worker runs it.
fn effort_for(
    basis: &Basis,
    call: &Call,
    profile: Option<&profiles::Profile>,
    model: &Model,
    session_model: bool,
) -> Result<Effort, String> {
    let takes = providers::efforts(model);
    let check = |effort: Effort| -> Result<Effort, String> {
        if takes.is_empty() || takes.contains(&effort) {
            Ok(effort)
        } else {
            Err(format!(
                "{} takes {} effort, not {effort}.",
                providers::model_name(model),
                providers::efforts_text(model)
            ))
        }
    };
    if let Some(text) = &call.effort {
        return check(providers::parse_effort(text)?);
    }
    if let Some(effort) = profile.and_then(|profile| profile.effort) {
        // The profile's effort goes with the model it runs (its own, or the
        // session's). When the call chose another model, it is the nearest
        // effort that one takes.
        return if call.model.is_none() {
            check(effort).map_err(|why| {
                format!(
                    "The profile `{}` asks for {effort} effort. {why} Pass an effort of your own to start it anyway.",
                    profile.map_or("", |profile| profile.name.as_str())
                )
            })
        } else {
            Ok(providers::fit_effort(model, effort))
        };
    }
    // The session's own, as it is on its own model (the registered worker
    // runs it so), else the nearest one the model takes.
    Ok(if session_model {
        basis.worker.effort
    } else {
        providers::fit_effort(model, basis.worker.effort)
    })
}

/// The prompt cache the call or the profile asks for, `Some(true)` for the
/// long one.
fn cache_for(call: &Call, profile: Option<&profiles::Profile>) -> Result<Option<bool>, String> {
    match call.cache.as_deref() {
        Some(text) => crate::crew::long_cache_asked(text).map(Some),
        None => Ok(profile
            .and_then(|profile| profile.cache)
            .map(|cache| cache == Cache::OneHour)),
    }
}

#[cfg(test)]
mod tests;
