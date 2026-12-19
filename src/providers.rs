//! A registry ID like `claude-opus-5-5`, `gpt-6.2-sol`, or
//! `gemini-4-carbon` selects a model at its own provider. Aliases like
//! `opus`, `sol`, and `gemini` work the same way. Claude and Gemini use
//! their providers' API keys. OpenAI uses a ChatGPT login or an OpenAI API
//! key. A plain name follows the session's saved [`OpenAiAuth`].
//!
//! IDs are unique across providers. Use a prefix to run a model through
//! another account:
//!
//! - `chatgpt:<model>` uses the ChatGPT plan (`chatgpt:sol`).
//! - `openai:<model>` bills the API key per token (`openai:sol`).
//! - `openrouter:<slug>` uses an OpenRouter key for any model OpenRouter
//!   serves (for example, `openrouter:anthropic/claude-opus-5.5`).
//! - `cc:<model>` runs Claude in the Claude Code CLI on the user's Claude
//!   plan (`cc:opus`, `cc:fable`).
//! - `agy:<model>` runs the Antigravity CLI on the user's Google AI plan
//!   (`agy:neon`).
//!
//! Arko saves the model name with any prefix in `ModelSettings::model`. The
//! same name works in `session.json`, `arko --sessions`, and on the command
//! line.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use arko_ai::model::ModelType;
use arko_ai::{
    BillingKind, ChatGptWindows, GeminiThinkingLevel, GenerationConfig, LLMClient, Model,
    OpenAIRoute, OpenAIServiceTier, OpenRouterCatalog, OpenRouterReasoning, PlanUsage, Provider,
    ReasoningConfig, ReasoningEffort, ReasoningSummary, ServiceTier, SubscriptionPlan, UsageInfo,
};
use arko_workflows::budget::{CostLedger, CostSource};
use serde::{Deserialize, Serialize};

use crate::agents::{Effort, ModelSettings, default_handover};
use crate::credentials::{self, Need};
use crate::logins;
use crate::remote::protocol;
use crate::session::Settings;
use crate::{antigravity, claude_code};

/// The prefix of a model on OpenRouter, as `openrouter:<slug>`.
pub const OPENROUTER: &str = "openrouter:";
/// The prefix of a Claude model run in Claude Code, as `cc:<model>`.
pub const CLAUDE_CODE: &str = "cc:";
/// The long form of [`CLAUDE_CODE`], also accepted.
const CLAUDE_CODE_LONG: &str = "claude-code:";
/// The prefix of a model run in Antigravity, as `agy:<model>`.
pub const ANTIGRAVITY: &str = "agy:";
pub const ANTIGRAVITY_GROUP: &str = "Google · AI Plan";

pub(crate) const AGY_MODELS: &[(&str, &str)] = &[
    ("agy:gemini-4-neon", "agy:neon"),
    ("agy:gemini-4-argon", "agy:argon"),
    ("agy:gemini-4-hydrogen", "agy:hydrogen"),
    ("agy:gemini-helium", "agy:helium"),
    ("agy:gemini-3.8-flash", "agy:flash"),
    ("agy:claude-opus-5-5", "agy:opus"),
    ("agy:claude-sonnet-5-5", "agy:sonnet"),
    ("agy:gpt-oss-120b-medium", "agy:gpt-oss"),
];

/// Short names for the models people use most. A model with two goes by
/// the first in short (`carbon`, `hydrogen`). `gemini` names Google's most
/// capable Gemini 4 model, and `flash` Gemini 4 Hydrogen, which Google names
/// the upgrade from Gemini 3.8 Flash.
pub const ALIASES: [(&str, &str); 16] = [
    ("opus", "claude-opus-5-5"),
    ("fable", "claude-fable-5-2"),
    ("sonnet", "claude-sonnet-5-5"),
    ("haiku", "claude-haiku-5-5"),
    ("mythos", "claude-mythos-5-2"),
    ("sol", "gpt-6.2-sol"),
    ("astra", "gpt-6.3-astra"),
    ("terra", "gpt-6.1-terra"),
    ("luna", "gpt-6-luna"),
    ("carbon", "gemini-4-carbon"),
    ("gemini", "gemini-4-carbon"),
    ("argon", "gemini-4-argon"),
    ("neon", "gemini-4-neon"),
    ("hydrogen", "gemini-4-hydrogen"),
    ("flash", "gemini-4-hydrogen"),
    ("helium", "gemini-helium"),
];

/// Registry models and the exact slug each has on OpenRouter, one row for
/// each model OpenRouter also serves, written by hand from OpenRouter's
/// model list (checked on 2026-12-11). A slug names its model only by
/// equality, after one of [`OPENROUTER_ROUTING_SUFFIXES`] comes off (see
/// [`openrouter_equivalent`]), so a "-v2" variant, a fine-tune, or another
/// publisher's model is none of these. Nothing fills it from OpenRouter's
/// list, since that would need the guessing the table is there to avoid.
///
/// GPT-6.2 Sol and Astra have a second row, their `-pro` slug, which
/// OpenRouter serves as the same model with `reasoning.mode` set to `pro`
/// (OpenAI's API takes that as a request option, not a model). GPT-6.3
/// Astra has no pro mode, and OpenRouter no `-pro` slug for it.
///
/// An alias moved or added in [`ALIASES`] needs a row here, or its model in
/// [`NOT_ON_OPENROUTER`], and a test fails until it has one. A live test
/// (ignored by default) fails for a slug OpenRouter no longer lists.
pub const OPENROUTER_EQUIVALENTS: &[(&str, &str)] = &[
    // Claude
    ("claude-opus-5-5", "anthropic/claude-opus-5.5"),
    ("claude-opus-5", "anthropic/claude-opus-5"),
    ("claude-opus-4-8", "anthropic/claude-opus-4.8"),
    ("claude-opus-4-7", "anthropic/claude-opus-4.7"),
    ("claude-opus-4-6", "anthropic/claude-opus-4.6"),
    ("claude-opus-4-5-20251101", "anthropic/claude-opus-4.5"),
    ("claude-opus-4-1-20250805", "anthropic/claude-opus-4.1"),
    ("claude-fable-5-2", "anthropic/claude-fable-5.2"),
    ("claude-fable-5-1", "anthropic/claude-fable-5.1"),
    ("claude-fable-5", "anthropic/claude-fable-5"),
    ("claude-sonnet-5-5", "anthropic/claude-sonnet-5.5"),
    ("claude-sonnet-5", "anthropic/claude-sonnet-5"),
    ("claude-sonnet-4-6", "anthropic/claude-sonnet-4.6"),
    ("claude-sonnet-4-5-20250929", "anthropic/claude-sonnet-4.5"),
    ("claude-haiku-5-5", "anthropic/claude-haiku-5.5"),
    ("claude-haiku-4-5-20251001", "anthropic/claude-haiku-4.5"),
    // OpenAI
    ("gpt-6.3-astra", "openai/gpt-6.3-astra"),
    ("gpt-6.2-sol", "openai/gpt-6.2-sol"),
    ("gpt-6.2-sol", "openai/gpt-6.2-sol-pro"),
    ("gpt-6.2-astra", "openai/gpt-6.2-astra"),
    ("gpt-6.2-astra", "openai/gpt-6.2-astra-pro"),
    ("gpt-6.1-sol", "openai/gpt-6.1-sol"),
    ("gpt-6.1-terra", "openai/gpt-6.1-terra"),
    ("gpt-6-sol", "openai/gpt-6-sol"),
    ("gpt-6-astra", "openai/gpt-6-astra"),
    ("gpt-6-luna", "openai/gpt-6-luna"),
    ("gpt-5.6-sol", "openai/gpt-5.6-sol"),
    ("gpt-5.6-terra", "openai/gpt-5.6-terra"),
    ("gpt-5.6-luna", "openai/gpt-5.6-luna"),
    ("gpt-5.5-2026-04-23", "openai/gpt-5.5"),
    ("gpt-5.5-pro-2026-04-23", "openai/gpt-5.5-pro"),
    ("gpt-5.4-2026-03-05", "openai/gpt-5.4"),
    ("gpt-5.4-pro-2026-03-05", "openai/gpt-5.4-pro"),
    ("gpt-5.4-mini-2026-03-17", "openai/gpt-5.4-mini"),
    ("gpt-5.4-nano-2026-03-17", "openai/gpt-5.4-nano"),
    ("gpt-5.3-codex", "openai/gpt-5.3-codex"),
    ("gpt-5.2", "openai/gpt-5.2"),
    ("gpt-5.2-pro", "openai/gpt-5.2-pro"),
    ("gpt-5.1-2025-11-13", "openai/gpt-5.1"),
    ("gpt-5-2025-08-07", "openai/gpt-5"),
    ("gpt-5-pro-2025-10-06", "openai/gpt-5-pro"),
    ("gpt-5-mini-2025-08-07", "openai/gpt-5-mini"),
    ("gpt-5-nano-2025-08-07", "openai/gpt-5-nano"),
    ("gpt-4.1-2025-04-14", "openai/gpt-4.1"),
    ("gpt-4.1-mini-2025-04-14", "openai/gpt-4.1-mini"),
    ("gpt-4.1-nano-2025-04-14", "openai/gpt-4.1-nano"),
    ("o3-2025-04-16", "openai/o3"),
    ("o3-pro-2025-06-10", "openai/o3-pro"),
    // Gemini
    ("gemini-4-carbon", "google/gemini-4-carbon"),
    ("gemini-4-argon", "google/gemini-4-argon"),
    ("gemini-4-neon", "google/gemini-4-neon"),
    ("gemini-4-hydrogen", "google/gemini-4-hydrogen"),
    ("gemini-helium", "google/gemini-helium"),
    ("gemini-3.1-pro-preview", "google/gemini-3.1-pro-preview"),
    (
        "gemini-3.1-pro-preview-customtools",
        "google/gemini-3.1-pro-preview-customtools",
    ),
    ("gemini-3.8-flash", "google/gemini-3.8-flash"),
    ("gemini-3.7-flash", "google/gemini-3.7-flash"),
    ("gemini-3.6-flash", "google/gemini-3.6-flash"),
    ("gemini-3.5-flash", "google/gemini-3.5-flash"),
    ("gemini-3.5-flash-lite", "google/gemini-3.5-flash-lite"),
    ("gemini-3.1-flash-lite", "google/gemini-3.1-flash-lite"),
    (
        "gemini-3.1-flash-lite-preview",
        "google/gemini-3.1-flash-lite-preview",
    ),
    ("gemini-3-flash-preview", "google/gemini-3-flash-preview"),
    ("gemini-2.5-pro", "google/gemini-2.5-pro"),
    ("gemini-2.5-flash", "google/gemini-2.5-flash"),
    ("gemini-2.5-flash-lite", "google/gemini-2.5-flash-lite"),
];

/// The models [`ALIASES`] names that OpenRouter doesn't serve, so that every
/// alias has a row in [`OPENROUTER_EQUIVALENTS`] or a place here.
#[cfg_attr(not(test), allow(dead_code))]
pub const NOT_ON_OPENROUTER: [&str; 1] = ["claude-mythos-5-2"];

/// The registry ID of the model `slug` (without the `openrouter:` prefix)
/// names on OpenRouter, by [`OPENROUTER_EQUIVALENTS`]. The slug must equal a
/// row's exactly, after at most one of [`OPENROUTER_ROUTING_SUFFIXES`] comes
/// off, since those pick a provider or a free tier for the same model.
pub fn openrouter_equivalent(slug: &str) -> Option<&'static str> {
    let slug = OPENROUTER_ROUTING_SUFFIXES
        .iter()
        .find_map(|suffix| slug.strip_suffix(suffix))
        .unwrap_or(slug);
    OPENROUTER_EQUIVALENTS
        .iter()
        .find(|(_, equivalent)| *equivalent == slug)
        .map(|(id, _)| *id)
}

/// The suffixes of an OpenRouter slug that pick a provider or a free tier
/// for the same model, `:floor` (the cheapest provider), `:nitro` (the
/// fastest) and `:free`. A slug with one of them, and only one, is looked up
/// in [`OPENROUTER_EQUIVALENTS`] without it. Other suffixes stay part of the
/// slug.
pub const OPENROUTER_ROUTING_SUFFIXES: [&str; 3] = [":floor", ":nitro", ":free"];

/// Handover threshold when the input limit is unknown, as when the
/// OpenRouter catalog is unavailable. Uses 80% of 128k, the smallest common
/// context window on OpenRouter.
pub const UNKNOWN_LIMIT_HANDOVER: usize = 100_000;

/// Resolves a registry ID or alias with an optional route prefix.
pub fn resolve_model(name: &str) -> Result<Model, String> {
    let name = name.trim();
    for way in [OpenAiAuth::ChatGpt, OpenAiAuth::ApiKey] {
        if let Some(id) = strip_prefix(name, way.prefix()) {
            return registered(id)
                .ok()
                .filter(|model| model.provider == Provider::OpenAI)
                .map(|model| model.with_openai_route(way.route()))
                .ok_or_else(|| {
                    format!("`{name}` isn't an OpenAI model. Try `{}sol`.", way.prefix())
                });
        }
    }
    if let Some(slug) = strip_prefix(name, OPENROUTER) {
        if slug.is_empty() || slug.chars().any(char::is_whitespace) {
            return Err(format!(
                "`{name}` names no OpenRouter model. Give its slug, such as openrouter:anthropic/claude-opus-5.5"
            ));
        }
        return Ok(Model::openrouter(slug));
    }
    if let Some(rest) =
        strip_prefix(name, CLAUDE_CODE).or_else(|| strip_prefix(name, CLAUDE_CODE_LONG))
    {
        let model = registered(rest).map_err(|_| {
            format!(
                "`{name}` names no Claude model. Claude Code runs Claude models, such as cc:opus (claude-opus-5-5) or cc:fable (claude-fable-5-2){}",
                model_suggestion(rest).map(|close| format!(". Did you mean cc:{close}?")).unwrap_or_default()
            )
        })?;
        if model.provider != Provider::Anthropic {
            return Err(format!(
                "`{name}`: Claude Code runs Claude models, and {} isn't one ({} model)",
                model.id,
                provider_name(&model)
            ));
        }
        return Ok(Model::claude_code(model));
    }
    if let Some(id) = strip_prefix(name, ANTIGRAVITY) {
        let id = AGY_MODELS.iter().find_map(|(full, short)| {
            let full = &full[ANTIGRAVITY.len()..];
            let short = &short[ANTIGRAVITY.len()..];
            (full.eq_ignore_ascii_case(id) || short.eq_ignore_ascii_case(id)).then_some(full)
        });
        return id
            .and_then(|id| Model::get(Provider::Antigravity, id).ok())
            .ok_or_else(|| {
                format!("`{name}` isn't an Antigravity model. Try `agy:neon` or `agy:opus`.")
            });
    }
    registered(name)
}

pub(crate) fn is_antigravity_name(name: &str) -> bool {
    strip_prefix(name.trim(), ANTIGRAVITY).is_some()
}

/// A registered model by ID or alias.
fn registered(name: &str) -> Result<Model, String> {
    let id = ALIASES
        .iter()
        .find(|(alias, _)| alias.eq_ignore_ascii_case(name))
        .map_or(name, |(_, id)| id);
    Model::find(id).ok_or_else(|| unknown(name))
}

/// Where the error for an unknown model goes on from what is wrong to the
/// aliases and prefixes that would be right.
const UNKNOWN_HELP: &str = " Use a model ID, an alias (";

/// `error` from [`resolve_model`] without the list of aliases, for a line
/// or a note that has no room for them. It keeps what is wrong with the name
/// and what it may have meant.
pub fn briefly(error: &str) -> &str {
    error.split(UNKNOWN_HELP).next().unwrap_or(error)
}

/// The error for a name that names no model, with what it may have meant.
fn unknown(name: &str) -> String {
    let mut text = format!("`{name}` isn't a model Arko knows.");
    if name.contains('/') {
        text.push_str(&format!(
            " Models on OpenRouter take its prefix, as in openrouter:{name}."
        ));
    } else if let Some(close) = model_suggestion(name) {
        text.push_str(&format!(" Did you mean {close}?"));
    }
    text.push_str(&format!(
        "{UNKNOWN_HELP}{}), openrouter:<slug> for OpenRouter, cc:<model> for Claude Code (cc:opus) or agy:<model> for Antigravity (agy:neon).",
        ALIASES
            .iter()
            .map(|(alias, id)| format!("{alias} = {id}"))
            .collect::<Vec<_>>()
            .join(", ")
    ));
    text
}

/// The alias or registry ID closest to `name`, when it is close enough to be
/// a typo of it.
pub(crate) fn model_suggestion(name: &str) -> Option<String> {
    let name = name.to_ascii_lowercase();
    ALIASES
        .iter()
        .map(|(alias, _)| alias.to_string())
        .chain(Model::all().into_iter().map(|model| model.id))
        .map(|candidate| (distance(&name, &candidate), candidate))
        .filter(|(distance, candidate)| *distance <= (candidate.len() / 3).max(2))
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, candidate)| candidate)
}

/// The edit distance between two strings.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substituted = previous + usize::from(ca != *cb);
            previous = row[j + 1];
            row[j + 1] = substituted.min(row[j] + 1).min(previous + 1);
        }
    }
    row[b.len()]
}

pub(crate) fn strip_prefix<'a>(name: &'a str, prefix: &str) -> Option<&'a str> {
    let head = name.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| name[prefix.len()..].trim())
}

/// How a session saves `model`, meaning its registry ID, or with the prefix of its
/// route.
pub fn model_name(model: &Model) -> String {
    match model.provider {
        Provider::OpenAI => match model.openai_route {
            Some(route) => format!("{}{}", OpenAiAuth::from(route).prefix(), model.id),
            None => model.id.clone(),
        },
        Provider::OpenRouter => format!("{OPENROUTER}{}", model.id),
        Provider::ClaudeCode => format!("{CLAUDE_CODE}{}", model.id),
        Provider::Antigravity => format!("{ANTIGRAVITY}{}", model.id),
        _ => model.id.clone(),
    }
}

/// `name` (a model as [`model_name`] writes it) in as few characters as
/// still name it. That is its alias (`sol`, `cc:opus`), or else a long
/// OpenRouter slug cut short.
pub fn short_model_name(name: &str) -> String {
    if let Some((_, short)) = AGY_MODELS.iter().find(|(full, _)| *full == name) {
        return (*short).to_string();
    }
    let (prefix, id) = [
        CLAUDE_CODE,
        OpenAiAuth::ChatGpt.prefix(),
        OpenAiAuth::ApiKey.prefix(),
    ]
    .into_iter()
    .find_map(|prefix| name.strip_prefix(prefix).map(|id| (prefix, id)))
    .unwrap_or(("", name));
    if let Some((alias, _)) = ALIASES.iter().find(|(_, registry)| *registry == id) {
        return format!("{prefix}{alias}");
    }
    if name.starts_with(OPENROUTER) && name.chars().count() > 28 {
        return format!("{}…", name.chars().take(27).collect::<String>());
    }
    name.to_string()
}

/// The provider's name, as Arko's messages say it.
pub fn provider_name(model: &Model) -> &'static str {
    match model.provider {
        Provider::Anthropic => "Claude",
        Provider::OpenAI => "OpenAI",
        Provider::Google => "Gemini",
        Provider::OpenRouter => "OpenRouter",
        Provider::ClaudeCode => "Claude Code",
        Provider::Antigravity => "Antigravity",
    }
}

/// A Claude model on OpenRouter, as `anthropic/…`, or a `~anthropic/…-latest`
/// alias.
pub fn is_claude_slug(slug: &str) -> bool {
    slug.trim_start_matches('~').starts_with("anthropic/")
}

/// Returns whether a session or worker can request a longer prompt cache.
///
/// - Claude models on an API key, on OpenRouter, or in Claude Code offer
///   an hour instead of 5 minutes. Without an explicit choice, Claude Code
///   picks the duration (an hour on a Claude plan).
/// - OpenAI GPT-5.6 and later offer 12 hours instead of 30 minutes with
///   an API key. ChatGPT logins always use 30 minutes.
pub fn takes_long_cache(model: &Model, openai_auth: Option<OpenAiAuth>) -> bool {
    match model.provider {
        Provider::Anthropic | Provider::ClaudeCode => true,
        Provider::OpenRouter => is_claude_slug(&model.id),
        Provider::OpenAI => {
            way_of(model, openai_auth) == Some(OpenAiAuth::ApiKey)
                && model.supports_openai_prompt_cache_options()
        }
        Provider::Google | Provider::Antigravity => false,
    }
}

/// Labels for prompt cache durations on models that offer a choice
/// ([`takes_long_cache`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheChoice {
    /// "5m" or "30m".
    pub short: &'static str,
    /// "1h" or "12h".
    pub long: &'static str,
    /// "5 minutes" or "30 minutes".
    pub short_words: &'static str,
    /// "an hour" or "12 hours".
    pub long_words: &'static str,
    /// The cost of a long cache write ("twice" or "2.5 times" the input
    /// price). Short cache writes cost 1.25 times the input price on both.
    pub long_write: &'static str,
}

impl CacheChoice {
    /// Returns OpenAI's labels for OpenAI models and Claude's for the rest.
    pub fn of(model: &Model) -> Self {
        if model.provider == Provider::OpenAI {
            CacheChoice {
                short: "30m",
                long: "12h",
                short_words: "30 minutes",
                long_words: "12 hours",
                long_write: "2.5 times",
            }
        } else {
            CacheChoice {
                short: "5m",
                long: "1h",
                short_words: "5 minutes",
                long_words: "an hour",
                long_write: "twice",
            }
        }
    }
}

/// Requests the short cache explicitly in Claude Code because its default
/// can be longer. Other models default to the short cache.
pub fn ask_short_cache(model: &Model, generation: &mut GenerationConfig) {
    if model.provider == Provider::ClaudeCode {
        generation.long_prompt_cache = Some(false);
    }
}

/// What the session says, once, when OpenAI refuses the reasoning summaries
/// Arko asks for (the organization isn't verified for them). The framework
/// sends the request again without them, and no request asks again.
pub const THINKING_REFUSED: &str = "OpenAI gives reasoning summaries only to verified organizations, and this one isn't verified, so the agents' thinking isn't shown and Arko stops asking for it. Verifying the organization in OpenAI's settings turns it on for new sessions.";

/// Builds generation settings for `model` at the requested reasoning
/// `effort`. Enables fast mode where supported. Set `long_cache` for models
/// that support it ([`takes_long_cache`]).
///
/// Set `thinking_text` to request reasoning summaries for display. Claude
/// on an API key returns summarized thinking. Claude Code passes it through
/// automatically. Gemini supplies thoughts, and OpenAI and OpenRouter
/// supply reasoning summaries. If an OpenAI organization lacks verification
/// for summaries, the framework retries without them
/// ([`THINKING_REFUSED`]).
pub fn generation(
    model: &Model,
    effort: Effort,
    fast: bool,
    long_cache: bool,
    thinking_text: bool,
) -> Result<GenerationConfig, String> {
    let mut generation = GenerationConfig::default().with_prompt_caching(true);
    let reasons = model.model_type == ModelType::Reasoning;
    match model.provider {
        Provider::Anthropic | Provider::ClaudeCode => {
            if fast && !model.supports_anthropic_fast_mode() {
                return Err(format!(
                    "{} has no fast mode. Anthropic offers it on Claude Fable 5.2, Mythos 5.2, Opus 5.5, Opus 5 and Opus 4.8",
                    model_name(model)
                ));
            }
            // In Claude Code, the effort is the CLI's --effort.
            generation = generation.with_reasoning(
                ReasoningConfig::anthropic_adaptive_with_effort(effort.into()),
            );
            if fast {
                generation = generation.with_anthropic_fast_mode(true);
            }
            // The newer models leave their thinking's text out unless asked.
            if thinking_text && model.provider == Provider::Anthropic {
                generation = generation.with_anthropic_summarized_thinking(true);
            }
        }
        Provider::OpenAI => {
            if reasons {
                generation = generation
                    .with_reasoning(ReasoningConfig::openai(effort.into(), thinking_text));
            }
            if fast {
                generation = generation.with_openai_service_tier(OpenAIServiceTier::Fast);
            }
        }
        Provider::Antigravity => {
            if fast {
                return Err(format!(
                    "Arko doesn't support fast mode with {}",
                    model_name(model)
                ));
            }
        }
        Provider::Google => {
            if fast {
                return Err(format!(
                    "{} has no fast mode (Gemini models have none)",
                    model.id
                ));
            }
            if reasons {
                generation = generation.with_reasoning(ReasoningConfig::gemini(
                    gemini_level(model, effort),
                    thinking_text,
                ));
            }
        }
        Provider::OpenRouter => {
            if fast {
                return Err(format!(
                    "{} has no fast mode on OpenRouter (a :nitro slug, such as {}:nitro, prefers its fastest providers)",
                    model_name(model),
                    model_name(model)
                ));
            }
            // OpenRouter maps the effort to the model's own levels, and
            // ignores it for models that don't reason.
            let mut reasoning = OpenRouterReasoning::effort(reasoning_effort(effort));
            if thinking_text {
                reasoning = reasoning.with_summary(ReasoningSummary::Auto);
            }
            generation = generation.with_reasoning(ReasoningConfig::openrouter(reasoning));
        }
    }
    if long_cache {
        generation = generation.with_long_prompt_cache(true);
    }
    Ok(generation)
}

/// Returns the `/model` settings from `config` (model, effort, fast mode,
/// long cache, and handover size). Uses the Antigravity thought level or
/// the first effort that produces the configured reasoning settings with
/// `generation`. Uses `fallback` if neither yields an effort.
pub fn settings_of(config: &arko_agents::AgentConfig, fallback: Effort) -> ModelSettings {
    let model = &config.llm_config.model;
    let generation = &config.llm_config.generation_config;
    let effort = if model.provider == Provider::Antigravity {
        config
            .antigravity
            .as_ref()
            .and_then(|settings| settings.thought_level.as_deref())
            .and_then(|level| level.parse().ok())
            .unwrap_or(fallback)
    } else {
        let have = serde_json::to_value(&generation.reasoning).ok();
        efforts(model)
            .into_iter()
            .find(|effort| {
                [true, false].iter().any(|thinking_text| {
                    generation_of(model, *effort, *thinking_text).is_some_and(|candidate| {
                        serde_json::to_value(&candidate.reasoning).ok() == have
                    })
                })
            })
            .unwrap_or_else(|| fit_effort(model, fallback))
    };
    ModelSettings {
        model: model_name(model),
        effort,
        fast: generation.anthropic_fast_mode == Some(true)
            || generation.openai_service_tier == Some(OpenAIServiceTier::Fast),
        cache_1h: generation.long_prompt_cache == Some(true),
        handover_at: config
            .handover
            .as_ref()
            .and_then(|handover| handover.at_input_tokens),
    }
}

/// [`generation`] at `effort`, without fast mode or a long cache.
fn generation_of(model: &Model, effort: Effort, thinking_text: bool) -> Option<GenerationConfig> {
    generation(model, effort, false, false, thinking_text).ok()
}

/// Maps Arko's effort to a supported Gemini thinking level. Helium also
/// accepts minimal. Gemini 3 Pro uses high for medium.
fn gemini_level(model: &Model, effort: Effort) -> GeminiThinkingLevel {
    match effort {
        Effort::Minimal if model.is_gemini_helium() => GeminiThinkingLevel::Minimal,
        Effort::Minimal | Effort::Low => GeminiThinkingLevel::Low,
        Effort::Medium if !model.is_gemini_3_pro() => GeminiThinkingLevel::Medium,
        Effort::Xhigh | Effort::Max if model.supports_gemini_xhigh_thinking() => {
            GeminiThinkingLevel::XHigh
        }
        _ => GeminiThinkingLevel::High,
    }
}

fn reasoning_effort(effort: Effort) -> ReasoningEffort {
    match effort {
        Effort::Minimal | Effort::Low => ReasoningEffort::Low,
        Effort::Medium => ReasoningEffort::Medium,
        Effort::High => ReasoningEffort::High,
        Effort::Xhigh => ReasoningEffort::XHigh,
        Effort::Max => ReasoningEffort::Max,
    }
}

/// The default route for OpenAI models named without a prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "tui", derive(clap::ValueEnum))]
pub enum OpenAiAuth {
    /// The ChatGPT login (a Codex auth.json), whose usage counts against
    /// the ChatGPT plan.
    #[serde(rename = "chatgpt")]
    #[cfg_attr(feature = "tui", value(name = "chatgpt"))]
    ChatGpt,
    /// An OpenAI API key, billed per token.
    #[serde(rename = "api-key")]
    #[cfg_attr(feature = "tui", value(name = "api-key"))]
    ApiKey,
}

impl std::str::FromStr for OpenAiAuth {
    type Err = ();

    /// Its name as the flags take it, in any case.
    fn from_str(text: &str) -> Result<Self, ()> {
        match text.to_ascii_lowercase().as_str() {
            "chatgpt" => Ok(OpenAiAuth::ChatGpt),
            "api-key" => Ok(OpenAiAuth::ApiKey),
            _ => Err(()),
        }
    }
}

impl OpenAiAuth {
    /// Returns the name of the credential shown in the banner.
    pub fn describe(self) -> &'static str {
        match self {
            OpenAiAuth::ChatGpt => "ChatGPT login",
            OpenAiAuth::ApiKey => "OpenAI API key",
        }
    }

    pub fn prefix(self) -> &'static str {
        match self {
            Self::ChatGpt => "chatgpt:",
            Self::ApiKey => "openai:",
        }
    }

    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::ChatGpt => "chatgpt",
            Self::ApiKey => "openai",
        }
    }

    /// The model client's route for this way.
    pub fn route(self) -> OpenAIRoute {
        match self {
            OpenAiAuth::ChatGpt => OpenAIRoute::ChatGpt,
            OpenAiAuth::ApiKey => OpenAIRoute::ApiKey,
        }
    }
}

impl From<OpenAIRoute> for OpenAiAuth {
    fn from(route: OpenAIRoute) -> Self {
        match route {
            OpenAIRoute::ChatGpt => OpenAiAuth::ChatGpt,
            OpenAIRoute::ApiKey => OpenAiAuth::ApiKey,
        }
    }
}

/// Whether there is a ChatGPT login, meaning a Codex auth.json (`--codex-auth`,
/// ARKO_CODEX_AUTH, or Codex's own) or the OPENAI_OAUTH_* variables.
pub fn has_chatgpt_login(codex_auth: Option<&Path>) -> bool {
    credentials::codex_auth(codex_auth).is_some()
        || credentials::var("OPENAI_OAUTH_ACCESS_TOKEN").is_some()
        || credentials::codex_own_login().is_some_and(|path| path.is_file())
}

/// Selects OpenAI authentication for a new session. `flag` takes precedence
/// over `ARKO_OPENAI_AUTH`. Otherwise prefer an existing ChatGPT login over
/// an API key. If neither is available, ask for a ChatGPT login during
/// setup. The second value is true only when Arko chose automatically
/// between two available credentials.
pub fn choose_openai_auth(
    flag: Option<OpenAiAuth>,
    codex_auth: Option<&Path>,
) -> Result<(OpenAiAuth, bool), String> {
    if let Some(auth) = flag {
        return Ok((auth, false));
    }
    if let Some(value) = credentials::var(credentials::OPENAI_AUTH) {
        return value
            .trim()
            .parse::<OpenAiAuth>()
            .map(|auth| (auth, false))
            .map_err(|_| format!("ARKO_OPENAI_AUTH is `{value}`. Set it to chatgpt or api-key"));
    }
    let login = has_chatgpt_login(codex_auth);
    let key = credentials::var(credentials::OPENAI_KEY).is_some();
    Ok(match (login, key) {
        (false, true) => (OpenAiAuth::ApiKey, false),
        (login, key) => (OpenAiAuth::ChatGpt, login && key),
    })
}

/// The models a new session takes without `--model`, and what to tell the
/// user about where they came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultModels {
    pub main: String,
    /// The workers' model, when it differs from the main one.
    pub worker: Option<String>,
    /// Why the session doesn't run the last session's models as they were, because
    /// a credential one needs is gone.
    pub reason: Option<String>,
}

/// Selects models for a new session without `--model`. Reuses the last
/// session's main model and any distinct worker models if credentials are
/// still available. Otherwise tries [`model_by_credentials`].
///
/// If no credentials remain, Arko keeps the previous default so setup can
/// ask for the missing credential. Returns `None` without a previous model
/// or credentials. Apps must enable `antigravity` with
/// `Options::antigravity_helper` for an `agy:` model to be the default.
pub fn default_models(
    codex_auth: Option<&Path>,
    root: &Path,
    antigravity: bool,
) -> Option<DefaultModels> {
    choose_default(
        LastModels::load(root),
        |name| missing_in_app(name, codex_auth, antigravity),
        model_by_credentials(codex_auth, antigravity),
    )
}

/// What the model `name` needs that isn't there ([`missing_credential`]), in
/// an app that runs `agy:` models (`antigravity`) or one that doesn't, which
/// no credential changes.
pub(crate) fn missing_in_app(
    name: &str,
    codex_auth: Option<&Path>,
    antigravity: bool,
) -> Option<String> {
    if !antigravity && is_antigravity_name(name) {
        return Some(antigravity::UNSUPPORTED_HOST.to_string());
    }
    missing_credential(name, codex_auth)
}

/// Whether `needs` (from [`missing_credential`] or [`missing_in_app`]) is a
/// sentence of its own rather than the name of what's missing.
fn needs_is_sentence(needs: &str) -> bool {
    needs == antigravity::UNSUPPORTED_HOST || needs.starts_with(antigravity::CHECK_FAILED)
}

/// [`default_models`], from the last session's models, what a model needs
/// that isn't there, and the model the credentials allow.
fn choose_default(
    last: Option<LastModels>,
    missing: impl Fn(&str) -> Option<String>,
    by_credentials: Option<(&'static str, &'static str)>,
) -> Option<DefaultModels> {
    let Some(last) = last else {
        let (main, _) = by_credentials?;
        return Some(DefaultModels {
            main: main.to_string(),
            worker: None,
            reason: None,
        });
    };
    // A different provider is a visible change. Keep the requested OpenAI
    // route rather than silently billing the same model another way.
    let openai =
        |name: &str| resolve_model(name).is_ok_and(|model| model.provider == Provider::OpenAI);
    let by_credentials = by_credentials.filter(|(main, _)| !(openai(&last.main) && openai(main)));
    match missing(&last.main) {
        None => {
            let worker = last.worker.filter(|worker| worker != &last.main);
            let (worker, reason) = match worker {
                Some(worker) => match missing(&worker) {
                    None => (Some(worker), None),
                    Some(_) if openai(&worker) && openai(&last.main) => (Some(worker), None),
                    Some(needs) => {
                        let next = &last.main;
                        let note = if needs_is_sentence(&needs) {
                            format!(
                                "Your last session's workers ran {worker}. {needs} They run {next} now."
                            )
                        } else {
                            format!(
                                "Your last session's workers ran {worker}, which needs {needs}, so they run {next} now."
                            )
                        };
                        (None, Some(note))
                    }
                },
                None => (None, None),
            };
            Some(DefaultModels {
                main: last.main,
                worker,
                reason,
            })
        }
        Some(needs) => match by_credentials {
            Some((main, _)) => Some(DefaultModels {
                reason: Some(if needs_is_sentence(&needs) {
                    format!("Your last session ran {}. {needs}", last.main)
                } else {
                    format!("Your last session ran {}, which needs {needs}.", last.main)
                }),
                main: main.to_string(),
                worker: None,
            }),
            // No credential lets this app run the last model, so it asks for
            // one.
            None if needs == antigravity::UNSUPPORTED_HOST => None,
            // The setup screen asks for exactly what it needs.
            None => Some(DefaultModels {
                main: last.main,
                worker: None,
                reason: None,
            }),
        },
    }
}

/// Returns the first available model and the reason for choosing it.
/// Returns `None` if none of these apply:
///
/// 1. Claude Opus 5.5 in Claude Code if signed in on a Claude plan
/// 2. Opus with an Anthropic API key
/// 3. GPT-6.2 Sol with a ChatGPT login
/// 4. Opus on OpenRouter
/// 5. Sol with an OpenAI API key
/// 6. Gemini 4 Carbon with a Gemini key
/// 7. An `agy:` model if signed in and the app enables `antigravity`
/// 8. Opus in Claude Code if installed but signed out (setup helps the user
///    sign in)
pub fn model_by_credentials(
    codex_auth: Option<&Path>,
    antigravity: bool,
) -> Option<(&'static str, &'static str)> {
    first_by_credentials(Credentials {
        claude_code: claude_code::find_cli().map(|_| claude_code::check_recent().is_ok()),
        anthropic: credentials::var(credentials::ANTHROPIC_KEY).is_some(),
        chatgpt: has_chatgpt_login(codex_auth),
        openrouter: credentials::var(credentials::OPENROUTER_KEY).is_some(),
        openai: credentials::var(credentials::OPENAI_KEY).is_some(),
        gemini: gemini_key().is_some(),
        antigravity: antigravity
            .then(|| antigravity::default_model(AGY_MODELS))
            .flatten(),
    })
}

/// Which credentials there are, for [`first_by_credentials`].
#[derive(Debug, Clone, Copy, Default)]
struct Credentials {
    /// Whether Claude Code is signed in, when it is installed.
    claude_code: Option<bool>,
    anthropic: bool,
    chatgpt: bool,
    openrouter: bool,
    openai: bool,
    gemini: bool,
    antigravity: Option<&'static str>,
}

/// [`model_by_credentials`]'s order.
fn first_by_credentials(have: Credentials) -> Option<(&'static str, &'static str)> {
    let opus_on_plan = "cc:claude-opus-5-5";
    if have.claude_code == Some(true) {
        Some((
            opus_on_plan,
            "Claude Code is signed in, on your Claude plan",
        ))
    } else if have.anthropic {
        Some(("claude-opus-5-5", "ANTHROPIC_API_KEY is set"))
    } else if have.chatgpt {
        Some(("gpt-6.2-sol", "there is a ChatGPT login"))
    } else if have.openrouter {
        Some((
            "openrouter:anthropic/claude-opus-5.5",
            "OPENROUTER_API_KEY is set",
        ))
    } else if have.openai {
        Some(("gpt-6.2-sol", "OPENAI_API_KEY is set"))
    } else if have.gemini {
        Some(("gemini-4-carbon", "GEMINI_API_KEY is set"))
    } else if let Some(model) = have.antigravity {
        Some((model, "Antigravity is signed in"))
    } else if have.claude_code.is_some() {
        Some((opus_on_plan, "Claude Code is installed"))
    } else {
        None
    }
}

/// What a provider's models need, as Arko's notes say it.
pub fn credential_name(provider: &Provider) -> &'static str {
    match provider {
        Provider::Anthropic => "ANTHROPIC_API_KEY",
        Provider::OpenAI => CHATGPT_LOGIN_OR_KEY,
        Provider::Google => "GEMINI_API_KEY",
        Provider::OpenRouter => "OPENROUTER_API_KEY",
        Provider::ClaudeCode => CLAUDE_CODE_SIGNED_IN,
        Provider::Antigravity => antigravity::SIGN_IN,
    }
}

/// What OpenAI models reached `way` need, as Arko's notes say it, and with
/// no way either credential.
pub fn openai_credential(way: Option<OpenAiAuth>) -> &'static str {
    match way {
        Some(OpenAiAuth::ChatGpt) => CHATGPT_LOGIN,
        Some(OpenAiAuth::ApiKey) => credentials::OPENAI_KEY,
        None => CHATGPT_LOGIN_OR_KEY,
    }
}

/// A provider's name in `remote::Models::reachable`.
pub fn provider_key(provider: &Provider) -> &'static str {
    provider.as_telemetry_str()
}

/// What the model `name` needs that isn't there, as Arko's notes say it,
/// and `None` when its credential is there.
pub fn missing_credential(name: &str, codex_auth: Option<&Path>) -> Option<String> {
    let Ok(model) = resolve_model(name) else {
        return Some(KNOWN_MODEL.to_string());
    };
    let missing = match model.provider {
        Provider::Anthropic => credentials::var(credentials::ANTHROPIC_KEY).is_none(),
        Provider::OpenAI => {
            let default = choose_openai_auth(None, codex_auth)
                .ok()
                .map(|(auth, _)| auth);
            let way = way_of(&model, default);
            let have = match way {
                Some(OpenAiAuth::ChatGpt) => has_chatgpt_login(codex_auth),
                Some(OpenAiAuth::ApiKey) => credentials::var(credentials::OPENAI_KEY).is_some(),
                None => false,
            };
            return (!have).then(|| openai_credential(way).to_string());
        }
        Provider::Google => gemini_key().is_none(),
        Provider::OpenRouter => credentials::var(credentials::OPENROUTER_KEY).is_none(),
        Provider::Antigravity => return antigravity::needs_model(&model.id),
        Provider::ClaudeCode => {
            return match claude_code::find_cli().map(|_| claude_code::check_recent()) {
                Some(Ok(_)) => None,
                Some(Err(claude_code::Problem::Outdated { .. })) => {
                    Some(CLAUDE_CODE_UPDATED.to_string())
                }
                Some(Err(_)) => Some(CLAUDE_CODE_SIGNED_IN.to_string()),
                None => Some(CLAUDE_CODE_INSTALLED.to_string()),
            };
        }
    };
    missing.then(|| {
        match model.provider {
            Provider::Anthropic => "ANTHROPIC_API_KEY",
            Provider::Google => "GEMINI_API_KEY",
            _ => "OPENROUTER_API_KEY",
        }
        .to_string()
    })
}

/// Whether there is a ChatGPT login and an OpenAI API key, read through
/// `var`. The login is the OPENAI_OAUTH_* variables, or a Codex auth.json
/// among `auth_files` (Codex's own when there are none).
fn openai_credentials(
    var: &impl Fn(&str) -> Option<String>,
    auth_files: &[PathBuf],
) -> (bool, bool) {
    let login = (var("OPENAI_OAUTH_ACCESS_TOKEN").is_some()
        && var("OPENAI_OAUTH_ACCOUNT_ID").is_some())
        || auth_files.iter().any(|path| path.is_file())
        || (auth_files.is_empty()
            && credentials::codex_own_login().is_some_and(|path| path.is_file()));
    (login, var(credentials::OPENAI_KEY).is_some())
}

/// The way of OpenAI models named without a prefix for a session that has
/// none, read through `var` as [`choose_openai_auth`] chooses it, meaning
/// ARKO_OPENAI_AUTH, else the ChatGPT login when there is one, else the API
/// key, and `None` without either.
fn available_openai_auth(
    var: &impl Fn(&str) -> Option<String>,
    auth_files: &[PathBuf],
) -> Option<OpenAiAuth> {
    if let Some(way) = var(credentials::OPENAI_AUTH).and_then(|value| value.trim().parse().ok()) {
        return Some(way);
    }
    match openai_credentials(var, auth_files) {
        (true, _) => Some(OpenAiAuth::ChatGpt),
        (false, true) => Some(OpenAiAuth::ApiKey),
        (false, false) => None,
    }
}

/// The way of OpenAI models named without a prefix for a session that has
/// none, as [`available_openai_auth`] chooses it in this process.
pub fn spare_openai_auth(codex_auth: Option<&Path>) -> Option<OpenAiAuth> {
    available_openai_auth(&credentials::var, &credentials::codex_auths(codex_auth))
}

/// Returns the reasoning efforts the provider accepts for `model`, lowest
/// first. Models without reasoning have an empty list.
pub fn efforts(model: &Model) -> Vec<Effort> {
    use Effort::{High, Low, Max, Medium, Minimal, Xhigh};
    let all = vec![Low, Medium, High, Xhigh, Max];
    match model.provider {
        Provider::Anthropic | Provider::ClaudeCode => {
            let mut efforts = vec![Low, Medium, High];
            if model.supports_anthropic_xhigh_effort() {
                efforts.push(Xhigh);
            }
            if model.supports_anthropic_max_effort() {
                efforts.push(Max);
            }
            efforts
        }
        Provider::OpenAI if model.model_type != ModelType::Reasoning => Vec::new(),
        Provider::OpenAI => {
            let id = model.id.as_str();
            let pro = |version: &str| id.starts_with(&format!("gpt-{version}-pro"));
            if model.is_openai_gpt_6_3_astra()
                || model.is_openai_gpt_6_2()
                || model.is_openai_gpt_6_astra()
                || model.is_openai_gpt_6_sol_or_luna()
                || model.is_openai_gpt_5_6()
            {
                all
            } else if pro("5.5") || pro("5.4") || pro("5.2") {
                vec![Medium, High, Xhigh]
            } else if pro("5") {
                vec![High]
            } else if id.starts_with("gpt-5.5")
                || id.starts_with("gpt-5.4")
                || id.starts_with("gpt-5.2")
                || id.starts_with("gpt-5.3")
            {
                vec![Low, Medium, High, Xhigh]
            } else {
                vec![Low, Medium, High]
            }
        }
        Provider::Google if model.model_type != ModelType::Reasoning => Vec::new(),
        Provider::Google if model.is_gemini_3_pro() => vec![Low, High],
        Provider::Google if model.is_gemini_helium() => vec![Minimal, Low, Medium, High, Xhigh],
        Provider::Google if model.supports_gemini_xhigh_thinking() => {
            vec![Low, Medium, High, Xhigh]
        }
        Provider::Google => vec![Low, Medium, High],
        Provider::Antigravity => antigravity::efforts(&model.id),
        // OpenRouter maps each effort to the model's own levels.
        Provider::OpenRouter => all,
    }
}

/// The effort `model` runs at when `wanted` was asked for without a check, which is
/// `wanted` when it takes it, else the highest it takes below it, else its
/// lowest. (A model that doesn't reason keeps `wanted`, which it ignores.)
pub fn fit_effort(model: &Model, wanted: Effort) -> Effort {
    let efforts = efforts(model);
    if efforts.is_empty() || efforts.contains(&wanted) {
        return wanted;
    }
    efforts
        .iter()
        .rev()
        .find(|effort| **effort < wanted)
        .or(efforts.first())
        .copied()
        .unwrap_or(wanted)
}

/// Parses an effort name or lists the choices.
pub fn parse_effort(text: &str) -> Result<Effort, String> {
    text.trim().parse::<Effort>().map_err(|_| {
        format!(
            "`{text}` isn't an effort. The efforts are minimal, low, medium, high, xhigh, and max."
        )
    })
}

/// What the user is told when `model` can't be used. It needs `needs`
/// (from [`missing_credential`] or [`credential_name`]), and how to get it.
pub fn needs_text(model: &str, needs: &str) -> String {
    if needs_is_sentence(needs) {
        needs.to_string()
    } else if let Some(action) = antigravity::action(needs) {
        format!("{model} needs {needs}. {action}")
    } else if needs == CLAUDE_CODE_SIGNED_IN {
        format!("{model} needs Claude Code signed in. Sign in with `claude auth login`.")
    } else if needs == CLAUDE_CODE_UPDATED {
        format!("{model} needs Claude Code updated. Update it with `claude update`.")
    } else if needs.starts_with("Claude Code") {
        format!("{model} needs {needs}.")
    } else if needs == CHATGPT_LOGIN {
        format!(
            "{model} needs a ChatGPT login. `codex login` signs in, and /chatgpt add PATH adds a Codex auth.json."
        )
    } else {
        format!("{model} needs {needs}. /keys adds API keys.")
    }
}

/// What a model on the ChatGPT login needs when there is none.
pub const CHATGPT_LOGIN: &str = "a ChatGPT login";

/// What an OpenAI model named without a prefix needs in a session with
/// neither OpenAI credential.
pub(crate) const CHATGPT_LOGIN_OR_KEY: &str = "a ChatGPT login or OPENAI_API_KEY";

/// What a `cc:` model needs when Claude Code isn't installed, signed in, or
/// new enough.
pub(crate) const CLAUDE_CODE_INSTALLED: &str = "Claude Code installed";
pub(crate) const CLAUDE_CODE_SIGNED_IN: &str = "Claude Code signed in";
pub(crate) const CLAUDE_CODE_UPDATED: &str = "Claude Code updated";

/// What a model Arko no longer knows needs.
pub(crate) const KNOWN_MODEL: &str = "a model Arko knows (it no longer knows this one)";

/// The efforts `model` takes, as a sentence's list, such as `low, medium or high`.
pub fn efforts_text(model: &Model) -> String {
    let names: Vec<String> = efforts(model).iter().map(Effort::to_string).collect();
    match names.as_slice() {
        [] => "no effort (it doesn't reason)".to_string(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} or {last}", rest.join(", ")),
    }
}

/// A group of the models `/model` offers, with one way to reach them and
/// what it needs when that isn't there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelGroup {
    /// The provider and the way, as the picker heads it ("Anthropic · Claude
    /// Plan").
    pub name: String,
    /// What the way needs that isn't there, which keeps its models from
    /// being chosen.
    pub needs: Option<String>,
    /// Each model's name as `/model` takes it, with its alias.
    pub models: Vec<(String, &'static str)>,
}

impl ModelGroup {
    /// Returns the way the group reaches OpenAI, or `None` for a group of
    /// other models. `default` is the session's way for OpenAI models named
    /// without a prefix, as the menu was built with
    /// ([`models::openai_auth`](crate::models::openai_auth) of an open
    /// session, [`NewSessionModels::openai_auth`](crate::models::NewSessionModels::openai_auth)
    /// before one opens).
    pub fn openai_auth(&self, default: Option<OpenAiAuth>) -> Option<OpenAiAuth> {
        self.models.iter().find_map(|(name, _)| {
            let model = resolve_model(name).ok()?;
            (model.provider == Provider::OpenAI)
                .then(|| way_of(&model, Some(plain_way(default))))
                .flatten()
        })
    }

    /// Returns the provider of the group's models (`claude_code`,
    /// `anthropic`, `openai`, `gemini`, `openrouter`, or `antigravity`), or
    /// `None` when the group lists no model Arko knows. Both OpenAI groups
    /// are `openai`. [`openai_auth`](Self::openai_auth) tells them apart, and
    /// [`Models::reachable`](crate::remote::Models::reachable) names their
    /// credentials `chatgpt` and `openai`.
    pub fn provider(&self) -> Option<&'static str> {
        self.models.iter().find_map(|(name, _)| {
            resolve_model(name)
                .ok()
                .map(|model| provider_key(&model.provider))
        })
    }

    /// Returns the group's way in a few words, to show beside a model's
    /// name ("Opus 5.5 · Anthropic API"). It is "Claude Plan", "Anthropic
    /// API", "ChatGPT Plan", "OpenAI API", "Google API", "OpenRouter API",
    /// or "Google AI Plan", or `None` when the group lists no model Arko
    /// knows. `default` is as for [`openai_auth`](Self::openai_auth).
    pub fn way(&self, default: Option<OpenAiAuth>) -> Option<&'static str> {
        self.models.iter().find_map(|(name, _)| {
            let model = resolve_model(name).ok()?;
            let way = way_of(&model, Some(plain_way(default)));
            Some(way_names(&model.provider, way).1)
        })
    }

    /// Returns why the group's models can't be used, from what it
    /// [`needs`](Self::needs), or `None` when they can be.
    /// [`Lack::words`](crate::models::Lack::words) says it in a few words.
    pub fn lack(&self) -> Option<crate::models::Lack> {
        self.needs.as_deref().map(crate::models::Lack::of)
    }
}

/// The way OpenAI models named without a prefix go `auth`, in a few words
/// ("ChatGPT Plan", "OpenAI API"), as the picker's groups name it.
pub(crate) fn openai_way_name(auth: OpenAiAuth) -> &'static str {
    way_names(&Provider::OpenAI, Some(auth)).1
}

/// Returns the heading of a group in the model picker and its way in a few
/// words, for the models of `provider`. `way` tells OpenAI's two groups
/// apart.
fn way_names(provider: &Provider, way: Option<OpenAiAuth>) -> (&'static str, &'static str) {
    match (provider, way) {
        (Provider::ClaudeCode, _) => ("Anthropic · Claude Plan", "Claude Plan"),
        (Provider::Anthropic, _) => ("Anthropic · API", "Anthropic API"),
        (Provider::OpenAI, Some(OpenAiAuth::ApiKey)) => ("OpenAI · API", "OpenAI API"),
        (Provider::OpenAI, _) => ("OpenAI · ChatGPT Plan", "ChatGPT Plan"),
        (Provider::Google, _) => ("Google · API", "Google API"),
        (Provider::OpenRouter, _) => ("OpenRouter · API", "OpenRouter API"),
        (Provider::Antigravity, _) => (ANTIGRAVITY_GROUP, "Google AI Plan"),
    }
}

/// What the picker says beside Claude Mythos, on any route.
pub const MYTHOS_ACCESS: &str = "Needs access through Anthropic's Cyber Verification Program";

/// Claude Code's words when the API turns down the model it asked for,
/// because it doesn't exist or the account may not use it (Claude Code
/// 2.1.299: "There's an issue with the selected model (claude-mythos-5-1).
/// It may not exist or you may not have access to it.").
const CLAUDE_CODE_NO_ACCESS: &str = "you may not have access to it";

/// What the model picker says beside the model `name` (as `/model` takes
/// it), when there is something to know before choosing it. Claude Mythos
/// is open only to organizations Anthropic has verified.
pub fn model_note(name: &str) -> Option<&'static str> {
    let model = resolve_model(name).ok()?;
    (model.is_mythos_5_2() || model.is_mythos_5_1()).then_some(MYTHOS_ACCESS)
}

/// A failed request's error `message`, with why the model may be refused
/// added where the message shows it, as when Claude Code turned down Claude Mythos,
/// which needs access through Anthropic's Cyber Verification Program.
pub fn explain_error(message: &str) -> std::borrow::Cow<'_, str> {
    if message.contains("claude-mythos") && message.contains(CLAUDE_CODE_NO_ACCESS) {
        format!(
            "{message} Claude Mythos needs access through Anthropic's Cyber Verification Program."
        )
        .into()
    } else {
        message.into()
    }
}

/// Returns one OpenAI group. The group of `plain` (the picker's way for
/// plain names) takes plain names unless the current model used the
/// prefix, so the picker can mark it as selected. What the group needs is
/// what its way needs.
fn openai_group(
    way: OpenAiAuth,
    plain: OpenAiAuth,
    current: &[&str],
    needs: &impl Fn(&str) -> Option<String>,
) -> ModelGroup {
    let (name, _) = way_names(&Provider::OpenAI, Some(way));
    let plain = plain == way;
    let models = [
        ("gpt-6.2-sol", "sol", "chatgpt:sol", "openai:sol"),
        ("gpt-6.3-astra", "astra", "chatgpt:astra", "openai:astra"),
        ("gpt-6.1-terra", "terra", "chatgpt:terra", "openai:terra"),
        ("gpt-6-luna", "luna", "chatgpt:luna", "openai:luna"),
    ]
    .into_iter()
    .map(|(id, alias, login, key)| {
        let full = format!("{}{id}", way.prefix());
        if plain && (!current.contains(&full.as_str()) || current.contains(&id)) {
            (id.to_string(), alias)
        } else {
            (
                full,
                match way {
                    OpenAiAuth::ChatGpt => login,
                    OpenAiAuth::ApiKey => key,
                },
            )
        }
    })
    .collect();
    ModelGroup {
        name: name.to_string(),
        needs: needs(&format!("{}gpt-6.2-sol", way.prefix())),
        models,
    }
}

/// Returns the models `/model` offers with usable groups first. `needs`
/// checks a sample from each group. `openai_auth` is the default for plain
/// names. Each group includes any `current` models that belong to it.
/// OpenRouter lists recent picks, newest first, or one model to start with.
pub fn model_menu(
    needs: impl Fn(&str) -> Option<String>,
    openai_auth: Option<OpenAiAuth>,
    current: &[&str],
    recent: &[String],
) -> Vec<ModelGroup> {
    let default = plain_way(openai_auth);
    let other = match default {
        OpenAiAuth::ChatGpt => OpenAiAuth::ApiKey,
        OpenAiAuth::ApiKey => OpenAiAuth::ChatGpt,
    };
    // A group's name, a model that tells whether it is usable, and its models
    // with their aliases.
    type Group = (
        String,
        &'static str,
        &'static [(&'static str, &'static str)],
    );
    let groups: [Group; 5] = [
        (
            way_names(&Provider::ClaudeCode, None).0.to_string(),
            "cc:claude-opus-5-5",
            &[
                ("cc:claude-opus-5-5", "cc:opus"),
                ("cc:claude-fable-5-2", "cc:fable"),
                ("cc:claude-sonnet-5-5", "cc:sonnet"),
                ("cc:claude-haiku-5-5", "cc:haiku"),
                ("cc:claude-mythos-5-2", "cc:mythos"),
            ],
        ),
        (
            way_names(&Provider::Anthropic, None).0.to_string(),
            "claude-opus-5-5",
            &[
                ("claude-opus-5-5", "opus"),
                ("claude-fable-5-2", "fable"),
                ("claude-sonnet-5-5", "sonnet"),
                ("claude-haiku-5-5", "haiku"),
                ("claude-mythos-5-2", "mythos"),
            ],
        ),
        (
            way_names(&Provider::Google, None).0.to_string(),
            "gemini-4-carbon",
            &[
                ("gemini-4-carbon", "carbon"),
                ("gemini-4-argon", "argon"),
                ("gemini-4-neon", "neon"),
                ("gemini-4-hydrogen", "hydrogen"),
                ("gemini-helium", "helium"),
            ],
        ),
        (
            way_names(&Provider::OpenRouter, None).0.to_string(),
            "openrouter:anthropic/claude-opus-5.5",
            &[("openrouter:anthropic/claude-opus-5.5", "")],
        ),
        (
            ANTIGRAVITY_GROUP.to_string(),
            antigravity::default_model(AGY_MODELS).unwrap_or(AGY_MODELS[0].0),
            AGY_MODELS,
        ),
    ];
    let mut menu: Vec<ModelGroup> = groups
        .into_iter()
        .map(|(name, sample, models)| ModelGroup {
            name,
            needs: needs(sample),
            models: models
                .iter()
                .filter(|(model, _)| {
                    model
                        .strip_prefix(ANTIGRAVITY)
                        .is_none_or(|id| antigravity::offers(id) != Some(false))
                })
                .map(|(model, alias)| (model.to_string(), *alias))
                .collect(),
        })
        .collect();
    menu.insert(2, openai_group(default, default, current, &needs));
    menu.insert(3, openai_group(other, default, current, &needs));
    // OpenRouter's models are the ones picked.
    if !recent.is_empty() {
        menu[5].models = recent
            .iter()
            .take(crate::openrouter::RECENT)
            .map(|name| (name.clone(), ""))
            .collect();
    }
    // The agents' own models, where the list leaves them out.
    for name in current {
        if menu
            .iter()
            .any(|group| group.models.iter().any(|(model, _)| model == name))
        {
            continue;
        }
        let Ok(model) = resolve_model(name) else {
            continue;
        };
        let group = match model.provider {
            Provider::ClaudeCode => 0,
            Provider::Anthropic => 1,
            Provider::OpenAI if way_of(&model, Some(default)) == Some(other) => 3,
            Provider::OpenAI => 2,
            Provider::Google => 4,
            Provider::OpenRouter => 5,
            Provider::Antigravity => 6,
        };
        menu[group].models.push((name.to_string(), ""));
    }
    // The ways that can be used first, in their order.
    menu.sort_by_key(|group| group.needs.is_some());
    menu
}

/// The models of the last session started, kept in Arko's folder for the
/// next session's default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastModels {
    pub main: String,
    /// The workers' model, when it differed from the main one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker: Option<String>,
    /// The effort each model last ran at, by the model's name as a session
    /// saves it (`claude-opus-5-5`, `openrouter:acme/model`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub efforts: std::collections::BTreeMap<String, String>,
}

/// The file in Arko's folder that holds [`LastModels`].
const LAST_MODELS_FILE: &str = "last-model.json";

impl LastModels {
    /// The last session's models, if one was saved and can be read.
    pub fn load(root: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(root.join(LAST_MODELS_FILE)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Keeps a new session's models for the next session's default. Only
    /// sessions with a terminal count, because a `-p` run is often a script or a
    /// one-off, and its model shouldn't change what the next interactive
    /// session starts on.
    pub fn remember(root: &Path, settings: &Settings) -> std::io::Result<()> {
        let mut efforts = Self::load(root)
            .map(|last| last.efforts)
            .unwrap_or_default();
        efforts.insert(
            settings.main.model.clone(),
            settings.main.effort.to_string(),
        );
        if settings.worker.model != settings.main.model {
            efforts.insert(
                settings.worker.model.clone(),
                settings.worker.effort.to_string(),
            );
        }
        Self {
            main: settings.main.model.clone(),
            worker: (settings.worker.model != settings.main.model)
                .then(|| settings.worker.model.clone()),
            efforts,
        }
        .write(root)
    }

    /// Keeps the effort `model` was switched to, for the next time it is
    /// chosen. Nothing is kept before a session has kept its models.
    pub fn remember_effort(root: &Path, model: &Model, effort: Effort) -> std::io::Result<()> {
        let Some(mut last) = Self::load(root) else {
            return Ok(());
        };
        last.efforts.insert(model_name(model), effort.to_string());
        last.write(root)
    }

    fn write(&self, root: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(root)?;
        let path = root.join(LAST_MODELS_FILE);
        let temporary = root.join(format!("{LAST_MODELS_FILE}.tmp"));
        std::fs::write(&temporary, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(temporary, path)
    }

    /// The effort `model` last ran at, when it still takes it.
    pub fn effort_of(root: &Path, model: &str) -> Option<Effort> {
        let model = resolve_model(model).ok()?;
        let kept = Self::load(root)?.efforts.get(&model_name(&model))?.clone();
        let effort = parse_effort(&kept).ok()?;
        efforts(&model).contains(&effort).then_some(effort)
    }
}

/// The Gemini API key, as every part of Arko reads it (the one saved in the
/// keyring, else GOOGLE_API_KEY, else GEMINI_API_KEY in the environment).
pub fn gemini_key() -> Option<String> {
    credentials::key_value(&credentials::GEMINI)
}

/// Checks a new session's choices that depend on the OpenAI auth, meaning Fast
/// mode with an API key only on the models OpenAI offers it for. (Over the
/// ChatGPT login arko checks it at the first request.)
pub fn check_openai_choices(settings: &Settings) -> Result<(), String> {
    for model in [&settings.main, &settings.worker] {
        if model.fast {
            check_openai_fast(&resolve_model(&model.model)?, settings.openai_auth)?;
        }
    }
    Ok(())
}

pub(crate) fn check_openai_fast(model: &Model, default: Option<OpenAiAuth>) -> Result<(), String> {
    if model.provider == Provider::OpenAI
        && way_of(model, default) == Some(OpenAiAuth::ApiKey)
        && !model.pricing.offers_tier(&ServiceTier::Fast)
    {
        return Err(format!(
            "{} has no Fast mode with an API key",
            model_name(model)
        ));
    }
    Ok(())
}

/// Why there is no model client.
pub enum Failure {
    /// Credentials are missing, or the auth file fails.
    Need(Need),
    Other(String),
}

/// The model client for the session's models, meaning each provider with the
/// credentials it needs, and Claude Code checked, meaning installed and
/// signed in. OpenAI is reached both ways when both credentials are there,
/// and models named without a prefix go the session's [`OpenAiAuth`].
pub fn client(
    codex_auth: Option<&Path>,
    root: &Path,
    settings: &Settings,
) -> Result<LLMClient, Failure> {
    // Debug builds can talk to a local test model server (the full-screen
    // view's end-to-end checks run the real binary on one), both ways.
    #[cfg(debug_assertions)]
    if let Some(url) = std::env::var("ARKO_TEST_MODEL_URL")
        .ok()
        .filter(|url| !url.is_empty())
    {
        return Ok(test_client(&url, settings.openai_auth));
    }
    if let Some(model) = [&settings.main, &settings.worker]
        .into_iter()
        .find(|model| model.in_antigravity())
    {
        if let Some(Err(problem)) = antigravity::status().as_deref() {
            return Err(Failure::Need(Need::Antigravity {
                model: model.model.clone(),
                problem: problem.clone(),
            }));
        }
        for model in [&settings.main, &settings.worker] {
            if let Ok(resolved) = resolve_model(&model.model)
                && resolved.provider == Provider::Antigravity
                && antigravity::offers(&resolved.id) == Some(false)
            {
                return Err(Failure::Other(needs_text(
                    &model.model,
                    antigravity::MODEL_ACCESS,
                )));
            }
        }
    }
    client_with(
        settings,
        root,
        credentials::var,
        credentials::codex_auths(codex_auth),
        claude_code::check_recent,
    )
}

/// A client that reaches OpenAI models at the test server `url` both ways,
/// with `default` (else the API key) for models named without a prefix.
#[cfg(debug_assertions)]
fn test_client(url: &str, default: Option<OpenAiAuth>) -> LLMClient {
    use base64::Engine;
    let part = |json: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json);
    // A token that doesn't expire, so no refresh is tried.
    let token = format!(
        "{}.{}.test",
        part(r#"{"alg":"none"}"#),
        part(r#"{"exp":4102444800}"#)
    );
    use arko_ai::providers::openai::OpenAIClient;
    LLMClient::new()
        .with_openai_client(
            OpenAIClient::new_chatgpt_oauth(&token, None, "test-account").with_base_url(url),
        )
        .with_openai_client(OpenAIClient::new("test-key").with_base_url(url))
        .with_openai_default_route(default.unwrap_or(OpenAiAuth::ApiKey).route())
}

/// The way of an OpenAI `model`, its own when its name has a prefix, else
/// `default` (the session's way for models named without one).
pub fn way_of(model: &Model, default: Option<OpenAiAuth>) -> Option<OpenAiAuth> {
    model.openai_route.map(OpenAiAuth::from).or(default)
}

/// The way the model picker lists OpenAI models named without a prefix, for
/// a session whose way for them is `default`. A session without one sends
/// them over the ChatGPT login ([`client_with`]), so the picker's group, its
/// prices, and what its models need all take that way.
pub(crate) fn plain_way(default: Option<OpenAiAuth>) -> OpenAiAuth {
    default.unwrap_or(OpenAiAuth::ChatGpt)
}

/// [`client`], with the settings read through `var`, the Codex auth.json
/// files the user named (else Codex's own), and how Claude Code is checked.
/// OpenRouter's client carries the settings in Arko's folder `root`.
fn client_with(
    settings: &Settings,
    root: &Path,
    var: impl Fn(&str) -> Option<String>,
    auth_files: Vec<PathBuf>,
    check_claude_code: impl Fn() -> Result<claude_code::Ready, claude_code::Problem>,
) -> Result<LLMClient, Failure> {
    let models = [&settings.main, &settings.worker]
        .into_iter()
        .map(|model| Ok((model, resolve_model(&model.model)?)))
        .collect::<Result<Vec<(&ModelSettings, Model)>, String>>()
        .map_err(Failure::Other)?;
    let uses = |provider: Provider| models.iter().any(|(_, model)| model.provider == provider);
    let (login, _) = openai_credentials(&var, &auth_files);
    // The way of OpenAI models named without a prefix, the session's own
    // also when its credential is gone, since they never go the other way.
    // Sessions saved before the choice existed reached them over the ChatGPT
    // login. A session without one and without such a model takes the way
    // there is, so that `/model worker` can move workers there after the
    // conversation has started.
    let plain = models
        .iter()
        .any(|(_, model)| model.provider == Provider::OpenAI && model.openai_route.is_none());
    let default = match settings.openai_auth {
        Some(way) => Some(way),
        None if plain => Some(plain_way(None)),
        None => available_openai_auth(&var, &auth_files),
    };
    // The ways the session's models take, which must be there. The other
    // way is there too when its credential is.
    let needed = |way: OpenAiAuth| {
        models.iter().any(|(_, model)| {
            model.provider == Provider::OpenAI && way_of(model, default) == Some(way)
        })
    };
    // OpenRouter's privacy settings may be in its file. Without them read, a
    // session that uses OpenRouter doesn't start, and one that doesn't gets no
    // OpenRouter client, which a later model or profile could use unrestricted.
    let routing =
        var(credentials::OPENROUTER_KEY).map(|_| crate::openrouter::Settings::read_to_use(root));
    if uses(Provider::OpenRouter)
        && let Some(Err(error)) = &routing
    {
        return Err(Failure::Other(error.clone()));
    }
    let routing_read = !matches!(routing, Some(Err(_)));
    if let Some(Err(error)) = &routing {
        eprintln!("arko: {error} OpenRouter stays off in this session.");
    }
    // The OPENAI_OAUTH_* variables are the login only when no Codex
    // auth.json is named.
    let from_env = |with_login: bool| {
        LLMClient::from_env_with(|name| {
            let wanted = if name.starts_with("OPENAI_OAUTH_") {
                with_login && auth_files.is_empty()
            } else if name == credentials::OPENROUTER_KEY {
                routing_read
            } else {
                true
            };
            wanted.then(|| var(name)).flatten()
        })
    };
    let mut client = match (from_env(true), needed(OpenAiAuth::ChatGpt)) {
        (Ok(client), _) => client,
        // A login no model of the session needs that fails (part of the
        // OPENAI_OAUTH_* variables) is left out.
        (Err(_), false) => from_env(false).map_err(|error| Failure::Other(error.to_string()))?,
        (Err(error), true) => return Err(Failure::Other(error.to_string())),
    };
    if client.has_provider(&Provider::OpenRouter)
        && let Some(key) = var(credentials::OPENROUTER_KEY)
        && let Some(Ok(routing)) = &routing
    {
        client.set_openrouter_client(crate::openrouter::client_with(&key, routing, None));
    }
    let wanted = needed(OpenAiAuth::ChatGpt);
    if !client.has_openai_route(OpenAIRoute::ChatGpt) && (wanted || login) {
        match logins::chatgpt_accounts(&logins::paths_in_use_of(&auth_files), None) {
            Ok((accounts, problems)) => {
                // A login left out is said, while the others serve.
                for problem in problems.iter().filter(|_| wanted) {
                    eprintln!("arko: {problem}");
                }
                client = client.with_chatgpt_accounts(accounts);
            }
            Err(problem) if wanted => {
                let (model, _) = models
                    .iter()
                    .find(|(_, model)| {
                        model.provider == Provider::OpenAI
                            && way_of(model, default) == Some(OpenAiAuth::ChatGpt)
                    })
                    .expect("a model on the ChatGPT login");
                return Err(Failure::Need(Need::ChatGptLogin {
                    model: model.model.clone(),
                    problem,
                }));
            }
            // (A login no model needs, which a later one can't use either.)
            Err(_) => {}
        }
    }
    if let Some(way) = default {
        client = client.with_openai_default_route(way.route());
    }
    for (settings, model) in &models {
        let reached = match model.provider {
            Provider::ClaudeCode | Provider::Antigravity => true,
            Provider::OpenAI => {
                way_of(model, default).is_some_and(|way| client.has_openai_route(way.route()))
            }
            _ => client.has_provider(&model.provider),
        };
        if reached {
            continue;
        }
        let model_name = settings.model.clone();
        return Err(Failure::Need(match model.provider {
            Provider::Anthropic => Need::AnthropicKey { model: model_name },
            Provider::OpenAI => Need::OpenAiKey { model: model_name },
            Provider::Google => Need::GeminiKey { model: model_name },
            Provider::OpenRouter => Need::OpenRouterKey { model: model_name },
            Provider::ClaudeCode | Provider::Antigravity => {
                unreachable!("CLI models take no client")
            }
        }));
    }
    if let Some((settings, _)) = models
        .iter()
        .find(|(_, model)| model.provider == Provider::ClaudeCode)
    {
        match check_claude_code() {
            Ok(ready) => {
                if let Some(warning) = ready.warning() {
                    eprintln!("arko: {warning}");
                }
            }
            Err(problem) => {
                return Err(Failure::Need(Need::ClaudeCode {
                    model: settings.model.clone(),
                    problem,
                }));
            }
        }
    }
    Ok(client)
}

/// Checks each OpenRouter slug in a new session against the models that
/// support tool calls and match the settings in `root`. Fetches the list
/// without an API key only when the in-memory copy is stale. `local`
/// substitutes a test server for OpenRouter.
///
/// Unless `--handover-at` set `explicit_handover`, Arko uses each model's
/// context window to set the handover threshold. If the list is
/// unavailable, the session starts without validation and uses
/// [`UNKNOWN_LIMIT_HANDOVER`]. Returns a message for the user.
pub async fn check_openrouter(
    settings: &mut Settings,
    explicit_handover: bool,
    root: &Path,
    local: Option<&str>,
) -> Result<Vec<String>, String> {
    let uses = [&settings.main, &settings.worker]
        .iter()
        .any(|model| strip_prefix(&model.model, OPENROUTER).is_some());
    if !uses {
        return Ok(Vec::new());
    }
    // (A file that can't be read may hold the privacy settings, so the
    // session doesn't start on a guess.)
    let routing = crate::openrouter::Settings::read_to_use(root)?;
    let catalog = crate::openrouter::checked(root, &routing, local).await;
    apply_catalog(
        settings,
        catalog.as_deref(),
        explicit_handover,
        routing.filters_summary().as_deref(),
    )
}

/// [`check_openrouter`] with the catalog read (or why it couldn't be).
/// `filters` says what the OpenRouter settings rule out of the list (zero
/// data retention, a region), when they do.
fn apply_catalog(
    settings: &mut Settings,
    catalog: Result<&OpenRouterCatalog, &String>,
    explicit_handover: bool,
    filters: Option<&str>,
) -> Result<Vec<String>, String> {
    let mut notes = Vec::new();
    for model in [&mut settings.main, &mut settings.worker] {
        let Some(slug) = strip_prefix(&model.model, OPENROUTER).map(str::to_string) else {
            continue;
        };
        let name = model.model.clone();
        let note = |notes: &mut Vec<String>, text: String| {
            if !notes.contains(&text) {
                notes.push(text);
            }
        };
        let handover = |model: &ModelSettings| {
            crate::handover::shown(model.handover_at.unwrap_or(UNKNOWN_LIMIT_HANDOVER))
        };
        let catalog = match catalog {
            Ok(catalog) => catalog,
            Err(error) => {
                note(
                    &mut notes,
                    format!(
                        "Could not read OpenRouter's model catalog ({error}), so Arko can't check {name} or tell its context size. It hands over at {} tokens (--handover-at sets it).",
                        handover(model)
                    ),
                );
                continue;
            }
        };
        if slug.starts_with('@') {
            note(
                &mut notes,
                format!(
                    "Arko can't tell the context size of the preset {name}, so it hands over at {} tokens (--handover-at sets it).",
                    handover(model)
                ),
            );
            continue;
        }
        let Some(listed) = catalog.get(&slug) else {
            return Err(match filters {
                Some(filters) => format!(
                    "{name} isn't among the OpenRouter models that take tool calls and that your settings allow ({filters}). It may be a mistyped slug, or the settings rule it out. /openrouter changes them, and https://openrouter.ai/models lists the slugs."
                ),
                None => format!(
                    "{name} isn't in OpenRouter's model catalog of models that take tool calls. https://openrouter.ai/models lists the slugs (such as anthropic/claude-opus-5.5)"
                ),
            });
        };
        if listed
            .openrouter_info()
            .is_some_and(|info| !info.supports_parameter("tools"))
        {
            return Err(format!(
                "{name} doesn't take tool calls on OpenRouter, and Arko's agents work through tools"
            ));
        }
        if !explicit_handover {
            model.handover_at = Some(default_handover(
                &listed,
                None,
                &arko_ai::ChatGptWindows::default(),
            ));
        } else if let Some(most) =
            crate::agents::max_handover(&listed, None, &arko_ai::ChatGptWindows::default())
            && model.handover_at.is_some_and(|at| at > most)
        {
            // --handover-at, held under what the model leaves room for.
            model.handover_at = Some(most);
            note(
                &mut notes,
                format!(
                    "{name} hands over at {} tokens, the largest size Arko allows for its model.",
                    crate::handover::shown(most)
                ),
            );
        }
    }
    // What sessions read before the handover was set per model.
    settings.handover_at = settings.main.handover_at.unwrap_or(settings.handover_at);
    Ok(notes)
}

/// A usage window by its length, in whole days, else in whole hours, else in
/// minutes (`7 d`, `5 h`, `90 min`). `unknown` names one that doesn't say.
fn window_name(minutes: Option<u64>, unknown: &str) -> String {
    match minutes {
        Some(minutes) if minutes > 0 && minutes % (24 * 60) == 0 => {
            format!("{} d", minutes / (24 * 60))
        }
        Some(minutes) if minutes > 0 && minutes % 60 == 0 => format!("{} h", minutes / 60),
        Some(minutes) => format!("{minutes} min"),
        None => unknown.to_string(),
    }
}

/// A plan's usage windows, as the status line and `/cost` say them, as
/// `Claude plan 5 h 12%, 7 d 3%`. `None` when it reports no window.
pub fn plan_usage_text(usage: &PlanUsage) -> Option<String> {
    let windows = [(&usage.primary, "5 h"), (&usage.secondary, "7 d")]
        .into_iter()
        .filter_map(|(window, name)| {
            let window = window.as_ref()?;
            let name = window_name(window.window_minutes, name);
            Some(format!("{name} {:.0}%", window.used_percent))
        })
        .collect::<Vec<_>>();
    if windows.is_empty() {
        return None;
    }
    let credits = usage.credits.as_ref().and_then(credits_text);
    let extra = usage.extra_usage.as_ref().and_then(extra_usage_text);
    let mut text = format!("{} {}", plan_name(usage.plan), windows.join(", "));
    for part in credits.into_iter().chain(extra) {
        text.push_str(", ");
        text.push_str(&part);
    }
    Some(text)
}

/// Whether a Claude account's extra usage is on, or pays for requests now.
fn extra_usage_on(extra: &arko_ai::ExtraUsage) -> bool {
    extra.enabled == Some(true) || extra.in_use
}

/// A Claude account's extra usage, as a plan's usage line says it, such as "extra
/// usage $271.40 of $500.00" with its amounts, "extra usage $271.40 used"
/// without a limit, and "extra usage in use" or "extra usage on" when the
/// amounts aren't known. `None` when it isn't on.
fn extra_usage_text(extra: &arko_ai::ExtraUsage) -> Option<String> {
    extra_usage_words(extra, "extra usage ")
}

/// A Claude account's extra usage, as the full-screen view's status line
/// says it, as "extra usage: $271.40 of $500.00", "extra usage: $271.40 used",
/// "extra usage in use", or "extra usage on". `None` when it isn't on.
// Only the full-screen view says it, so a build without it leaves it unused.
#[cfg_attr(not(feature = "tui"), allow(dead_code))]
pub fn extra_usage_figure(extra: &arko_ai::ExtraUsage) -> Option<String> {
    extra_usage_words(extra, "extra usage: ")
}

/// A Claude account's extra usage in words, with `label` before its amounts.
fn extra_usage_words(extra: &arko_ai::ExtraUsage, label: &str) -> Option<String> {
    if !extra_usage_on(extra) {
        return None;
    }
    // The amounts are in minor units of the currency (cents for USD).
    let places = extra.decimal_places.unwrap_or(2);
    let (before, after) = match extra.currency.as_deref() {
        None | Some("USD") => ("$", String::new()),
        Some(code) => ("", format!(" {code}")),
    };
    let amount = |minor: f64| {
        let major = minor / 10_f64.powi(places as i32);
        if before == "$" && places == 2 {
            return protocol::dollars(major);
        }
        format!("{before}{:.*}", places as usize, major)
    };
    Some(match (extra.used_credits, extra.monthly_limit) {
        (Some(used), Some(limit)) => {
            format!("{label}{} of {}{after}", amount(used), amount(limit))
        }
        (Some(used), None) => format!("{label}{}{after} used", amount(used)),
        _ if extra.in_use => "extra usage in use".to_string(),
        _ => "extra usage on".to_string(),
    })
}

/// A ChatGPT account's credits, as the status line says them, such as "credits
/// left 12.50", "has credits" when the backend gives no balance, or
/// "unlimited credits". `None` when it has none.
fn credits_text(credits: &arko_ai::PlanCredits) -> Option<String> {
    if credits.unlimited {
        return Some("unlimited credits".to_string());
    }
    if !credits.has_credits {
        return None;
    }
    Some(match credits.balance.as_deref().map(str::trim) {
        Some(balance) if !balance.is_empty() => format!("credits left {balance}"),
        _ => "has credits".to_string(),
    })
}

/// A ChatGPT account's credits, as the full-screen view's status line says
/// them, as "credits: 12.50" (the balance to two decimals, or as the backend
/// wrote it when it isn't a number), "has credits" when the backend gives no
/// balance, or "unlimited credits". `None` when it has none.
// Only the full-screen view says it, so a build without it leaves it unused.
#[cfg_attr(not(feature = "tui"), allow(dead_code))]
pub fn credits_figure(credits: &arko_ai::PlanCredits) -> Option<String> {
    if credits.unlimited {
        return Some("unlimited credits".to_string());
    }
    if !credits.has_credits {
        return None;
    }
    Some(match credits.balance.as_deref().map(str::trim) {
        Some(balance) if !balance.is_empty() => match balance.parse::<f64>() {
            Ok(number) if number.is_finite() => format!("credits: {number:.2}"),
            _ => format!("credits: {balance}"),
        },
        _ => "has credits".to_string(),
    })
}

/// `usage`'s windows (5 hours, 7 days), as the status gives them.
pub fn plan_windows(usage: &PlanUsage) -> Vec<crate::remote::PlanWindow> {
    [(&usage.primary, "5 h"), (&usage.secondary, "7 d")]
        .into_iter()
        .filter_map(|(window, name)| {
            let window = window.as_ref()?;
            Some(crate::remote::PlanWindow {
                label: window_name(window.window_minutes, name),
                used_percent: window.used_percent,
                resets_at: window.resets_at.and_then(|at| i64::try_from(at).ok()),
            })
        })
        .collect()
}

/// `usage` as the status gives a plan's usage, with its `text` and how many
/// ChatGPT logins are `set_aside`. Credits and extra usage are there only when
/// the text shows them.
pub fn plan_status(usage: &PlanUsage, text: String, set_aside: usize) -> crate::remote::PlanStatus {
    crate::remote::PlanStatus {
        plan: plan_name(usage.plan).to_string(),
        windows: plan_windows(usage),
        credits: usage.credits.clone().filter(arko_ai::PlanCredits::usable),
        set_aside,
        extra_usage: usage.extra_usage.clone().filter(extra_usage_on),
        text,
    }
}

/// Every plan's latest usage, in one line, so a session with agents on both
/// plans shows both.
pub fn plan_usage_line(plans: &std::collections::BTreeMap<String, String>) -> Option<String> {
    (!plans.is_empty()).then(|| plans.values().cloned().collect::<Vec<_>>().join(" · "))
}

/// The key [`plan_usage_text`]'s report of `plan` is kept under, by plan
/// (`Stats::plans`), and the plan as `/cost` names it.
pub fn plan_name(plan: Option<SubscriptionPlan>) -> &'static str {
    match plan {
        Some(SubscriptionPlan::ClaudeCode) => "Claude plan",
        Some(SubscriptionPlan::Antigravity) => "Google AI plan",
        // Reports saved before plans were named came from ChatGPT.
        Some(SubscriptionPlan::ChatGpt) | None => "ChatGPT plan",
    }
}

/// Returns the plan name shown by `/cost` for `model`. Claude Code uses a
/// Claude plan, Antigravity a Google AI plan, and OpenAI a ChatGPT plan if
/// `openai_auth` selects that login. Returns `None` for per-token billing
/// or an OpenAI model the session can't reach.
pub fn plan_of(model: &Model, openai_auth: Option<OpenAiAuth>) -> Option<&'static str> {
    match model.provider {
        Provider::ClaudeCode => Some(plan_name(Some(SubscriptionPlan::ClaudeCode))),
        Provider::Antigravity => Some(plan_name(Some(SubscriptionPlan::Antigravity))),
        Provider::OpenAI if way_of(model, openai_auth) == Some(OpenAiAuth::ChatGpt) => {
            Some(plan_name(Some(SubscriptionPlan::ChatGpt)))
        }
        _ => None,
    }
}

/// What a call would have cost at API list prices, meaning its estimate when a
/// plan covered it, else what it was billed.
pub(crate) fn at_api_prices(usage: &UsageInfo, billed: f64) -> f64 {
    match usage.billing {
        BillingKind::Subscription => usage.total_cost,
        // Calls billed in different ways, so the estimate covers them all,
        // those a plan paid for too.
        BillingKind::Mixed => usage.total_cost.max(billed),
        _ => billed,
    }
}

/// The plan that paid for calls of `model` whose usage was billed as
/// `billing`, by the model's provider, whatever the session reaches OpenAI
/// models by now (a run saved on the ChatGPT login stays the ChatGPT plan's
/// after the session moved to an API key). `None` for calls billed per
/// token.
// A run keeps its route. Older mixed totals don't separate plan and API
// tokens, so attribute those to the plan.
fn plan_that_paid(model: &Model, billing: BillingKind) -> Option<&'static str> {
    if !matches!(billing, BillingKind::Subscription | BillingKind::Mixed) {
        return None;
    }
    match model.provider {
        Provider::ClaudeCode => Some(plan_name(Some(SubscriptionPlan::ClaudeCode))),
        Provider::Antigravity => Some(plan_name(Some(SubscriptionPlan::Antigravity))),
        Provider::OpenAI => Some(plan_name(Some(SubscriptionPlan::ChatGpt))),
        _ => None,
    }
}

/// What the session's usage would have cost at API list prices, meaning what the
/// calls billed per token cost, and the list-price estimate of those a
/// plan covered (Claude Code, the ChatGPT login). `None` when nothing ran
/// on a plan, since what was billed says it all then.
#[cfg(test)]
pub fn api_price(ledger: &CostLedger) -> Option<f64> {
    let on_a_plan = ledger.entries.iter().any(|entry| {
        matches!(&entry.source, CostSource::Agent { usage, .. } if usage.billing == BillingKind::Subscription)
    });
    on_a_plan.then(|| {
        ledger
            .entries
            .iter()
            .map(|entry| match &entry.source {
                CostSource::Agent { usage, .. } => at_api_prices(usage, entry.amount),
                CostSource::Manual { .. } => entry.amount,
            })
            .sum()
    })
}

/// One line of `/cost`.
#[derive(Debug, Clone, PartialEq)]
pub struct CostLine {
    pub text: String,
    /// How many steps in it is shown, 0 for the headline, 1 for what belongs
    /// to it, 2 for what belongs to that.
    pub level: usize,
    /// It tells a part of what the line above it totals, so the terminal
    /// dims it.
    pub detail: bool,
}

impl CostLine {
    /// The line as it is printed, two spaces in for each level.
    pub fn indented(&self) -> String {
        format!("{}{}", "  ".repeat(self.level), self.text)
    }
}

/// The ledger can include calls from several plans before their runs end.
pub(crate) const MULTIPLE_PLANS: &str = "multiple plans";

/// Some agents' part of the costs (the main agent's, or the workers'), as
/// `/cost` adds it up from the ledger.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CostShare {
    /// What was billed, in dollars.
    pub billed: f64,
    /// What it would cost at API list prices.
    pub api: f64,
    pub input: usize,
    pub output: usize,
    /// The plan that covered its calls, when one did.
    pub plan: Option<&'static str>,
}

/// A part's token counts as `/cost` says them, such as "11.2B input and
/// 32.8M output tokens".
fn tokens_words(input: usize, output: usize) -> String {
    format!(
        "{} input and {} output tokens",
        protocol::tokens(input as u64),
        protocol::tokens(output as u64)
    )
}

impl CostShare {
    fn tokens(&self) -> String {
        tokens_words(self.input, self.output)
    }

    /// Adds a call that billed `billed`.
    fn add(&mut self, usage: &UsageInfo, billed: f64) {
        self.billed += billed;
        self.api += at_api_prices(usage, billed);
        self.input += usage.input_tokens;
        self.output += usage.output_tokens;
    }

    /// Whether it holds any call that reported tokens.
    pub fn used(&self) -> bool {
        self.input + self.output > 0
    }

    /// `parts` added up, with their plan when there is one part.
    pub fn sum(parts: &[CostShare]) -> CostShare {
        let mut sum = CostShare {
            plan: match parts {
                [one] => one.plan,
                _ => None,
            },
            ..CostShare::default()
        };
        for part in parts {
            sum.billed += part.billed;
            sum.api += part.api;
            sum.input += part.input;
            sum.output += part.output;
        }
        sum
    }
}

/// A run's model and total usage.
#[derive(Debug, Clone)]
pub struct RunCost {
    pub model: Model,
    pub usage: UsageInfo,
}

/// Returns the main agent's runs and the workers' runs, oldest first.
pub fn run_costs(workflow: &arko_workflows::Workflow) -> (Vec<RunCost>, Vec<RunCost>) {
    let mut results: Vec<_> = workflow
        .context()
        .agent_results
        .read()
        .iter()
        .map(|result| {
            let info = result.info();
            let run = RunCost {
                model: info.agent_config.llm_config.model.clone(),
                usage: info.usage.clone(),
            };
            (
                info.start_time,
                result.agent_name == crate::agents::MAIN,
                run,
            )
        })
        .collect();
    results.sort_by_key(|(start, ..)| *start);
    let (mut main, mut workers) = (Vec::new(), Vec::new());
    for (_, is_main, run) in results {
        if is_main {
            main.push(run);
        } else {
            workers.push(run);
        }
    }
    (main, workers)
}

/// What the run `handle` used (`usage`, its calls added up), in one line that
/// ends the news its lead gets. It is worded as `/cost` words the workers'
/// share, with a plan named when it covered the calls (`provider` is the
/// run's model's). `None` when no call reported tokens.
// Count mixed billing as per-token billing here. Arko can't currently
// produce a run with mixed billing.
pub(crate) fn run_usage_line(
    handle: &str,
    usage: &UsageInfo,
    provider: &Provider,
) -> Option<String> {
    if usage.input_tokens + usage.output_tokens == 0 {
        return None;
    }
    let mut used = CostShare::default();
    used.add(usage, usage.billed());
    if usage.billing == BillingKind::Subscription {
        used.plan = Some(plan_name(Some(match provider {
            Provider::ClaudeCode => SubscriptionPlan::ClaudeCode,
            Provider::Antigravity => SubscriptionPlan::Antigravity,
            _ => SubscriptionPlan::ChatGpt,
        })));
    }
    let count = |tokens: usize| protocol::tokens(tokens as u64);
    let cached = match usage.cached_tokens.unwrap_or(0) {
        0 => String::new(),
        tokens => format!(" ({} cached)", count(tokens)),
    };
    let tokens = format!(
        "{} input{cached} and {} output tokens",
        count(used.input),
        count(used.output)
    );
    Some(match used.plan {
        Some(plan) => format!(
            "{handle} ran on the {plan}, so nothing was billed per token. It used {tokens}, ≈ {} at API prices.",
            protocol::dollars(used.api)
        ),
        None => format!(
            "{handle} used {tokens}, {}.",
            protocol::dollars(used.billed)
        ),
    })
}

/// `/cost` says what the session was billed, and, for what ran on a plan, what
/// it would have cost at API prices, and the plan's usage windows. The main
/// agent and the workers are told apart when they were paid for
/// differently (one on a plan, the other per token).
#[cfg(test)]
pub fn cost_report(
    ledger: &CostLedger,
    settings: &Settings,
    main_runs: &[RunCost],
    plans: &[crate::remote::PlanStatus],
) -> Vec<CostLine> {
    let (main, workers) = cost_shares(ledger, settings, main_runs, &[], None, None);
    cost_lines(&main, &workers, plans)
}

/// Splits the main agent's and workers' costs by how their calls were paid.
/// The ledger includes calls in progress. A run's model identifies the plan
/// that paid for it, even after the session switches models.
pub fn cost_shares(
    ledger: &CostLedger,
    settings: &Settings,
    main_runs: &[RunCost],
    worker_runs: &[RunCost],
    current: Option<&Model>,
    active_plan: Option<&'static str>,
) -> (Vec<CostShare>, Vec<CostShare>) {
    let plan_of_settings = |model: &ModelSettings| {
        resolve_model(&model.model)
            .ok()
            .and_then(|model| plan_of(&model, settings.openai_auth))
    };
    let current_plan = match current {
        Some(model) => plan_of(model, settings.openai_auth),
        None => plan_of_settings(&settings.main),
    };
    let mut main = CostShare::default();
    let mut on_plan = CostShare::default();
    let mut metered = CostShare::default();
    let mut main_on_plan = false;
    for entry in &ledger.entries {
        let CostSource::Agent { agent_name, usage } = &entry.source else {
            continue;
        };
        if agent_name == crate::agents::MAIN {
            main.add(usage, entry.amount);
            main_on_plan |= usage.billing == BillingKind::Subscription;
        } else if usage.billing == BillingKind::Subscription {
            on_plan.add(usage, entry.amount);
        } else {
            metered.add(usage, entry.amount);
        }
    }
    if main_on_plan {
        main.plan = current_plan;
    }
    let main = split_by_run(main, main_runs.iter(), current_plan);
    // Several workers can have calls in progress at once. Keep per-token
    // calls separate even before the workflow records their runs.
    let mut workers = Vec::new();
    if on_plan.used() || on_plan.api > 0.0 {
        let plan = active_plan
            .or_else(|| plan_of_settings(&settings.worker))
            .or(Some(MULTIPLE_PLANS));
        on_plan.plan = plan;
        let runs = worker_runs
            .iter()
            .filter(|run| run.usage.billing == BillingKind::Subscription);
        workers = split_by_run(on_plan, runs, plan);
    }
    if metered.used() || metered.billed > 0.0 {
        workers.push(metered);
    }
    (main, workers)
}

/// Divides a ledger total among the runs that contributed to it. Calls not
/// yet in the runs count toward the current model.
fn split_by_run<'a>(
    total: CostShare,
    runs: impl Iterator<Item = &'a RunCost>,
    current_plan: Option<&'static str>,
) -> Vec<CostShare> {
    let mut parts: Vec<CostShare> = Vec::new();
    let part_of = |parts: &mut Vec<CostShare>, plan: Option<&'static str>| -> usize {
        match parts.iter().position(|part| part.plan == plan) {
            Some(at) => at,
            None => {
                parts.push(CostShare {
                    plan,
                    ..CostShare::default()
                });
                parts.len() - 1
            }
        }
    };
    for run in runs.filter(|run| run.usage.input_tokens + run.usage.output_tokens > 0) {
        let at = part_of(&mut parts, plan_that_paid(&run.model, run.usage.billing));
        parts[at].add(&run.usage, run.usage.billed());
    }
    if parts.is_empty() {
        return vec![total];
    }
    // The ledger and run snapshots can straddle the end of a turn.
    let recorded = CostShare::sum(&parts);
    let rest = CostShare {
        billed: (total.billed - recorded.billed).max(0.0),
        api: (total.api - recorded.api).max(0.0),
        input: total.input.saturating_sub(recorded.input),
        output: total.output.saturating_sub(recorded.output),
        plan: None,
    };
    if rest.used() || rest.billed > 0.0 || rest.api > 0.0 {
        let at = part_of(&mut parts, current_plan);
        let part = &mut parts[at];
        part.billed += rest.billed;
        part.api += rest.api;
        part.input += rest.input;
        part.output += rest.output;
    }
    let scale = |total: f64, sum: f64| {
        if sum > total && sum > 0.0 {
            total / sum
        } else {
            1.0
        }
    };
    let (billed, api) = (
        scale(total.billed, recorded.billed),
        scale(total.api, recorded.api),
    );
    let tokens = |total: usize, sum: usize, part: usize| match sum > total {
        true => (part as f64 * total as f64 / sum as f64).round() as usize,
        false => part,
    };
    for part in &mut parts {
        part.billed *= billed;
        part.api *= api;
        part.input = tokens(total.input, recorded.input, part.input);
        part.output = tokens(total.output, recorded.output, part.output);
    }
    parts
}

/// `/cost`'s lines for the main agent's parts `main` (see [`cost_shares`])
/// and the workers' parts, with the plans' usage (`plans`). The
/// headline comes first, and each line below it that belongs to another
/// (what the session would cost at API prices, its parts, the plan's usage)
/// is one level further in.
pub fn cost_lines(
    main: &[CostShare],
    worker_parts: &[CostShare],
    plans: &[crate::remote::PlanStatus],
) -> Vec<CostLine> {
    let line = |level: usize, detail: bool, text: String| CostLine {
        text,
        level,
        detail,
    };
    let total = CostShare::sum(main);
    let workers = CostShare::sum(worker_parts);
    let mut lines = vec![line(
        0,
        false,
        format!(
            "{} billed in this session · {}",
            protocol::dollars(total.billed + workers.billed),
            tokens_words(total.input + workers.input, total.output + workers.output)
        ),
    )];
    let parts: Vec<(&str, &CostShare)> = main
        .iter()
        .map(|part| ("main agent", part))
        .chain(worker_parts.iter().map(|part| ("workers", part)))
        .collect();
    let used: Vec<&(&str, &CostShare)> = parts.iter().filter(|(_, part)| part.used()).collect();
    let paid_alike = used.windows(2).all(|pair| pair[0].1.plan == pair[1].1.plan);
    if paid_alike {
        let plan = parts.iter().find_map(|(_, part)| part.plan);
        if let Some(plan) = plan {
            lines.push(line(
                1,
                false,
                if plan == MULTIPLE_PLANS {
                    format!(
                        "≈ {} at API prices, covered by your plans",
                        protocol::dollars(total.api + workers.api)
                    )
                } else {
                    format!(
                        "≈ {} at API prices, which the {plan} covers",
                        protocol::dollars(total.api + workers.api)
                    )
                },
            ));
        }
        if workers.used() {
            // (Under the line it is a part of.)
            let level = if plan.is_some() { 2 } else { 1 };
            lines.push(line(
                level,
                true,
                match plan {
                    Some(_) => format!(
                        "the workers' share ≈ {} at API prices · {}",
                        protocol::dollars(workers.api),
                        workers.tokens()
                    ),
                    None => format!(
                        "the workers' share is {} · {}",
                        protocol::dollars(workers.billed),
                        workers.tokens()
                    ),
                },
            ));
        }
    } else {
        // (Each part the main agent's runs were paid for in, on a plan or
        // per token, has a line of its own.)
        for (name, part) in &used {
            lines.push(line(
                1,
                true,
                match part.plan {
                    Some(plan) => {
                        let payer = if plan == MULTIPLE_PLANS {
                            "your plans".to_string()
                        } else {
                            format!("the {plan}")
                        };
                        format!(
                            "{name} ≈ {} at API prices, on {payer} · {}",
                            protocol::dollars(part.api),
                            part.tokens()
                        )
                    }
                    None => format!(
                        "{name} {}, billed per token · {}",
                        protocol::dollars(part.billed),
                        part.tokens()
                    ),
                },
            ));
        }
    }
    // Antigravity reports only for groups used here. Include them even when
    // the workers' share combines more than one way of paying.
    let used_plans = parts
        .iter()
        .filter_map(|(_, part)| part.plan)
        .chain([plan_name(Some(SubscriptionPlan::Antigravity))]);
    for plan in used_plans {
        if let Some(status) = plans.iter().find(|status| status.plan == plan) {
            let words = plan_used_words(status);
            if !lines.iter().any(|line| line.text == words) {
                lines.push(line(1, false, words));
            }
        }
    }
    lines
}

/// A plan's usage windows as a sentence, such as "95% of the Claude plan's
/// week used", "12% of the Claude plan's 5 hours used and 3% of its week
/// used", with its credits, extra usage, and set-aside logins after them.
fn plan_used_words(status: &crate::remote::PlanStatus) -> String {
    if status.plan == plan_name(Some(SubscriptionPlan::Antigravity)) {
        let mut groups: Vec<(&str, Vec<(f64, &str)>)> = Vec::new();
        for window in &status.windows {
            let Some((name, length)) = antigravity::group_window(&window.label) else {
                break;
            };
            match groups.last_mut() {
                Some((group, windows)) if *group == name => {
                    windows.push((window.used_percent, length))
                }
                _ => groups.push((name, vec![(window.used_percent, length)])),
            }
        }
        if !groups.is_empty() {
            return groups
                .into_iter()
                .map(|(name, windows)| format!("{name}. {}", used_windows(&status.plan, windows)))
                .collect::<Vec<_>>()
                .join(" · ");
        }
    }
    let mut text = used_windows(
        &status.plan,
        status
            .windows
            .iter()
            .map(|window| (window.used_percent, window.label.as_str())),
    );
    for part in status
        .credits
        .as_ref()
        .and_then(credits_text)
        .into_iter()
        .chain(status.extra_usage.as_ref().and_then(extra_usage_text))
    {
        text.push_str(", ");
        text.push_str(&part);
    }
    text.push_str(&crate::logins::set_aside_note(status.set_aside));
    text
}

fn used_windows<'a>(plan: &str, windows: impl IntoIterator<Item = (f64, &'a str)>) -> String {
    let windows: Vec<_> = windows
        .into_iter()
        .enumerate()
        .map(|(at, (used, label))| {
            let whose = if at == 0 {
                format!("the {plan}'s")
            } else {
                "its".to_string()
            };
            format!("{used:.0}% of {whose} {} used", window_words(label))
        })
        .collect();
    crate::and_list(&windows)
}

/// A usage window's length in words, from its label (`7 d`, `5 h`, `90 min`)
/// as `window_name` gives it, such as "week", "5 hours", "90 minutes".
fn window_words(label: &str) -> String {
    let count_of = |count: &str, one: &str, many: &str| match count {
        "1" => one.to_string(),
        count => format!("{count} {many}"),
    };
    match label.split_once(' ') {
        Some(("7", "d")) => "week".to_string(),
        Some((count, "d")) => count_of(count, "day", "days"),
        Some((count, "h")) => count_of(count, "hour", "hours"),
        Some((count, "min")) => count_of(count, "minute", "minutes"),
        _ => label.to_string(),
    }
}

/// The session's OpenAI default and the client's ChatGPT context windows.
#[derive(Debug, Clone, Default)]
pub struct OpenAiWay {
    auth: Arc<OnceLock<OpenAiAuth>>,
    windows: ChatGptWindows,
}

impl OpenAiWay {
    /// With windows of its own, all at their defaults.
    pub fn new(auth: Option<OpenAiAuth>) -> Self {
        Self {
            auth: Arc::new(auth.map(OnceLock::from).unwrap_or_default()),
            windows: ChatGptWindows::default(),
        }
    }

    /// The way with `windows`, which the session's model client goes by
    /// ([`arko_ai::LLMClient::chatgpt_windows`]).
    pub fn with_windows(mut self, windows: ChatGptWindows) -> Self {
        self.windows = windows;
        self
    }

    pub fn of(&self, model: &Model) -> Option<OpenAiAuth> {
        way_of(model, self.default_auth())
    }

    pub fn default_auth(&self) -> Option<OpenAiAuth> {
        self.auth.get().copied()
    }

    /// Returns true only when the session first gains a default.
    pub(crate) fn adopt(&self, way: OpenAiAuth) -> bool {
        self.auth.set(way).is_ok()
    }

    /// The context windows raised on the ChatGPT login
    /// ([`crate::context_window`]), shared with the model client.
    pub fn windows(&self) -> &ChatGptWindows {
        &self.windows
    }
}

impl From<Option<OpenAiAuth>> for OpenAiWay {
    fn from(auth: Option<OpenAiAuth>) -> Self {
        Self::new(auth)
    }
}

/// What the agents' configurations take from the session's providers
/// besides their models.
#[derive(Debug, Clone)]
pub struct Setup {
    /// The session's OpenAI default and ChatGPT windows.
    pub openai_auth: OpenAiWay,
    /// How Claude Code runs, for the agents on `cc:` models.
    pub claude_code: arko_agents::ClaudeCodeSettings,
    /// How the Antigravity CLI runs for `agy:` models.
    pub antigravity: arko_agents::AntigravitySettings,
}

impl Setup {
    /// With `openai_auth`, a way of its own, or the session's (shared).
    pub fn new(openai_auth: impl Into<OpenAiWay>) -> Self {
        Self {
            openai_auth: openai_auth.into(),
            claude_code: claude_code::settings(),
            antigravity: arko_agents::AntigravitySettings::default(),
        }
    }
}

/// What a refresh of the conversation costs on `model` now, in dollars, for
/// `cached` tokens read from the prompt cache and `written` tokens written to
/// it, at [`cache_prices`] (the long cache's write rate when `long_cache`),
/// and `output` tokens of reply, at the long-context rates above their
/// threshold and the fast mode's price when `fast`. 0 where the model has no
/// price.
pub(crate) fn refresh_price(
    model: &Model,
    cached: usize,
    written: usize,
    output: usize,
    fast: bool,
    long_cache: bool,
) -> f64 {
    let tokens = cached + written;
    let (write, read) = cache_prices(model, tokens, fast, long_cache);
    let pricing = model.pricing.at(std::time::SystemTime::now());
    let long = pricing
        .large_input_threshold
        .is_some_and(|threshold| tokens > threshold);
    let output_rate = long
        .then_some(pricing.large_output_cost_per_million)
        .flatten()
        .unwrap_or(pricing.output_cost_per_million);
    let tier = fast.then_some(arko_ai::ServiceTier::Fast);
    let output_rate = output_rate * pricing.tier_multiplier(tier.as_ref(), long);
    (cached as f64 * read + written as f64 * write + output as f64 * output_rate) / 1e6
}

/// Returns current prompt cache write and read prices per million tokens
/// for a conversation of `tokens` tokens. Applies long-context rates above
/// the threshold and fast-mode prices when `fast` is set. `long_cache`
/// selects the 1-hour Claude or 12-hour OpenAI write rate. Writes cost the
/// input price unless the provider charges extra.
pub fn cache_prices(model: &Model, tokens: usize, fast: bool, long_cache: bool) -> (f64, f64) {
    let pricing = model.pricing.at(std::time::SystemTime::now());
    let long = pricing
        .large_input_threshold
        .is_some_and(|threshold| tokens > threshold);
    let rate = |base: Option<f64>, large: Option<f64>| if long { large.or(base) } else { base };
    let input = rate(
        Some(pricing.input_cost_per_million),
        pricing.large_input_cost_per_million,
    )
    .unwrap_or(pricing.input_cost_per_million);
    let write = long_cache
        .then(|| {
            rate(
                pricing.cache_write_1h_cost_per_million,
                pricing.large_cache_write_1h_cost_per_million,
            )
        })
        .flatten()
        .or(rate(
            pricing.cache_write_cost_per_million,
            pricing.large_cache_write_cost_per_million,
        ))
        .unwrap_or(input);
    let read = rate(
        pricing.cached_input_cost_per_million,
        pricing.large_cached_input_cost_per_million,
    )
    .unwrap_or(input);
    let tier = fast.then_some(arko_ai::ServiceTier::Fast);
    let times = pricing.tier_multiplier(tier.as_ref(), long);
    (write * times, read * times)
}
#[cfg(test)]
mod tests {
    use super::*;
    use arko_ai::AnthropicCacheTtl;

    /// Codex's own login is the one in the settings' Codex home, also where
    /// Arko checks whether there is a ChatGPT login, so a test doesn't see
    /// the login of the computer it runs on.
    #[test]
    fn codex_own_login_is_looked_up_in_one_place() {
        if ["OPENAI_OAUTH_ACCESS_TOKEN", credentials::CODEX_AUTH]
            .iter()
            .any(|name| std::env::var_os(name).is_some())
        {
            return; // (Set in this process, so they come first.)
        }
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("arko");
        let signed_in = temp.path().join("signed-in");
        credentials::tests::write_login(&signed_in.join("auth.json"), "acct");
        let none = |_: &str| None;
        for (home, login) in [(signed_in, true), (temp.path().join("signed-out"), false)] {
            let env =
                credentials::Env::for_folder_in(None, false, Some(&root)).with_codex_home(&home);
            crate::context::with_env(env, || {
                assert_eq!(has_chatgpt_login(None), login, "{}", home.display());
                assert_eq!(openai_credentials(&none, &[]), (login, false));
            });
        }
    }

    /// The cache's prices are those in effect now, with the fast mode's at its
    /// price, and the long-context rates above their threshold.
    #[test]
    fn the_cache_is_priced_as_the_request_would_be() {
        let sol = resolve_model("sol").unwrap();
        let pricing = sol.pricing.at(std::time::SystemTime::now()).clone();
        let read = pricing
            .cached_input_cost_per_million
            .unwrap_or(pricing.input_cost_per_million);
        let (_, short) = cache_prices(&sol, 100_000, false, false);
        assert!((short - read).abs() < 1e-9);
        let (_, fast) = cache_prices(&sol, 100_000, true, false);
        assert!(
            (fast - 2.0 * read).abs() < 1e-9,
            "the fast mode costs twice"
        );
        let threshold = pricing.large_input_threshold.unwrap();
        let long_read = pricing
            .large_cached_input_cost_per_million
            .or(pricing.cached_input_cost_per_million)
            .unwrap();
        let (_, long) = cache_prices(&sol, threshold + 1, false, false);
        assert!((long - long_read).abs() < 1e-9);
        // A write costs 1.25 times the input price, and 2.5 times for
        // OpenAI's long cache, which Claude's hour charges at twice.
        let write = |model: &Model, long: bool| cache_prices(model, 100_000, false, long).0;
        assert!((write(&sol, false) - 1.25 * pricing.input_cost_per_million).abs() < 1e-9);
        assert!((write(&sol, true) - 2.5 * pricing.input_cost_per_million).abs() < 1e-9);
        let opus = resolve_model("opus").unwrap();
        let input = opus.pricing.input_cost_per_million;
        assert!((write(&opus, true) - 2.0 * input).abs() < 1e-9);
    }

    /// The long cache is Claude's hour on every Claude route, and OpenAI's
    /// 12 hours on GPT-5.6 and later with an API key. The ChatGPT login,
    /// earlier OpenAI models, and the other providers have none to choose.
    #[test]
    fn the_long_cache_is_each_routes_own() {
        use OpenAiAuth::{ApiKey, ChatGpt};
        let takes = |name: &str, auth| takes_long_cache(&resolve_model(name).unwrap(), auth);
        for name in ["opus", "cc:opus", "openrouter:anthropic/claude-opus-5.5"] {
            for auth in [None, Some(ApiKey), Some(ChatGpt)] {
                assert!(takes(name, auth), "{name} {auth:?}");
            }
            assert_eq!(CacheChoice::of(&resolve_model(name).unwrap()).long, "1h");
        }
        for name in ["sol", "luna", "gpt-5.6-sol", "gpt-6-astra"] {
            assert!(takes(name, Some(ApiKey)), "{name}");
            assert!(!takes(name, Some(ChatGpt)), "{name}");
            assert!(!takes(name, None), "{name}");
        }
        for name in [
            "gpt-5.5-2026-04-23",
            "gemini",
            "openrouter:openai/gpt-6-luna",
            "openrouter:deepseek/deepseek-v4",
        ] {
            assert!(!takes(name, Some(ApiKey)), "{name}");
        }
        let sol = resolve_model("sol").unwrap();
        let choice = CacheChoice::of(&sol);
        assert_eq!((choice.short, choice.long), ("30m", "12h"));
        // What the setting asks for, and the lifetime it reports, by auth.
        let long = generation(&sol, Effort::High, false, true, false).unwrap();
        let lifetime = |chatgpt| arko_ai::prompt_cache::prompt_cache_lifetime(&sol, &long, chatgpt);
        assert_eq!(
            lifetime(false),
            arko_ai::PromptCacheLifetime::Known(std::time::Duration::from_secs(12 * 3600))
        );
        assert_eq!(
            lifetime(true),
            arko_ai::PromptCacheLifetime::Known(std::time::Duration::from_secs(30 * 60))
        );
        let opus = resolve_model("opus").unwrap();
        let long = generation(&opus, Effort::High, false, true, false).unwrap();
        assert_eq!(
            arko_ai::prompt_cache::prompt_cache_lifetime(&opus, &long, false),
            arko_ai::PromptCacheLifetime::Known(std::time::Duration::from_secs(3600))
        );
    }
    use crate::agents::ModelSettings;

    /// An Arko folder that isn't there, so no OpenRouter settings.
    fn no_root() -> &'static Path {
        Path::new("/no/such/arko")
    }

    fn catalog(json: &str) -> OpenRouterCatalog {
        OpenRouterCatalog::from_json(json).unwrap()
    }

    fn model(name: &str) -> ModelSettings {
        ModelSettings {
            model: model_name(&resolve_model(name).unwrap()),
            effort: Effort::Xhigh,
            fast: false,
            cache_1h: false,
            handover_at: Some(default_handover(
                &resolve_model(name).unwrap(),
                None,
                &arko_ai::ChatGptWindows::default(),
            )),
        }
    }

    #[test]
    fn names_are_ids_aliases_or_a_prefixed_route() {
        for (name, provider, saved) in [
            ("opus", Provider::Anthropic, "claude-opus-5-5"),
            ("Fable", Provider::Anthropic, "claude-fable-5-2"),
            ("claude-fable-5-1", Provider::Anthropic, "claude-fable-5-1"),
            ("sol", Provider::OpenAI, "gpt-6.2-sol"),
            ("Astra", Provider::OpenAI, "gpt-6.3-astra"),
            ("gpt-6.2-astra", Provider::OpenAI, "gpt-6.2-astra"),
            ("gpt-6.1-sol", Provider::OpenAI, "gpt-6.1-sol"),
            ("gpt-6-astra", Provider::OpenAI, "gpt-6-astra"),
            ("Terra", Provider::OpenAI, "gpt-6.1-terra"),
            ("gpt-6.1-terra", Provider::OpenAI, "gpt-6.1-terra"),
            ("gpt-6-luna", Provider::OpenAI, "gpt-6-luna"),
            ("gemini", Provider::Google, "gemini-4-carbon"),
            ("carbon", Provider::Google, "gemini-4-carbon"),
            ("Argon", Provider::Google, "gemini-4-argon"),
            ("neon", Provider::Google, "gemini-4-neon"),
            ("hydrogen", Provider::Google, "gemini-4-hydrogen"),
            ("flash", Provider::Google, "gemini-4-hydrogen"),
            ("helium", Provider::Google, "gemini-helium"),
            (
                "gemini-3.1-pro-preview",
                Provider::Google,
                "gemini-3.1-pro-preview",
            ),
            ("gemini-3.8-flash", Provider::Google, "gemini-3.8-flash"),
            ("gemini-3.5-flash", Provider::Google, "gemini-3.5-flash"),
            (
                "openrouter:anthropic/claude-opus-5.5",
                Provider::OpenRouter,
                "openrouter:anthropic/claude-opus-5.5",
            ),
            (
                "OpenRouter:openai/gpt-6-luna:floor",
                Provider::OpenRouter,
                "openrouter:openai/gpt-6-luna:floor",
            ),
            ("cc:opus", Provider::ClaudeCode, "cc:claude-opus-5-5"),
            ("cc:fable", Provider::ClaudeCode, "cc:claude-fable-5-2"),
            ("haiku", Provider::Anthropic, "claude-haiku-5-5"),
            ("mythos", Provider::Anthropic, "claude-mythos-5-2"),
            ("cc:haiku", Provider::ClaudeCode, "cc:claude-haiku-5-5"),
            ("cc:mythos", Provider::ClaudeCode, "cc:claude-mythos-5-2"),
            (
                "claude-code:claude-opus-5-5",
                Provider::ClaudeCode,
                "cc:claude-opus-5-5",
            ),
        ] {
            let model = resolve_model(name).unwrap();
            assert_eq!(model.provider, provider, "{name}");
            let saved_name = model_name(&model);
            assert_eq!(saved_name, saved, "{name}");
            // The saved name names the same model.
            let again = resolve_model(&saved_name).unwrap();
            assert_eq!((again.provider, again.id), (model.provider, model.id));
        }
        // Claude Code models keep the registry's limits and prices.
        let cc = resolve_model("cc:opus").unwrap();
        let opus = resolve_model("opus").unwrap();
        assert_eq!(cc.max_input_tokens, opus.max_input_tokens);
    }

    #[test]
    fn a_name_that_names_no_model_says_what_was_meant() {
        let error = resolve_model("opsu").unwrap_err();
        assert!(error.contains("Did you mean opus?"), "{error}");
        assert!(error.contains("cc:<model>"), "{error}");
        assert!(error.contains("openrouter:<slug>"), "{error}");
        let error = resolve_model("anthropic/claude-opus-5.5").unwrap_err();
        assert!(
            error.contains("openrouter:anthropic/claude-opus-5.5"),
            "{error}"
        );
        let error = resolve_model("claude-opus-5.5").unwrap_err();
        assert!(error.contains("Did you mean claude-opus-5-5?"), "{error}");
        let error = resolve_model("cc:sol").unwrap_err();
        assert!(
            error.contains("gpt-6.2-sol isn't one (OpenAI model)"),
            "{error}"
        );
        let error = resolve_model("cc:opsu").unwrap_err();
        assert!(error.contains("Did you mean cc:opus?"), "{error}");
        assert!(resolve_model("openrouter:").is_err());
        assert!(resolve_model("no-such-model-at-all").is_err());
    }

    /// The text of the models' thinking is asked for where a provider
    /// needs asking, for the views to show, unless the session hides it, meaning
    /// Claude by API key for its summarized thinking (Claude Code passes it
    /// on by itself), OpenAI and OpenRouter for reasoning summaries, Gemini
    /// for its thoughts.
    #[test]
    fn the_thinking_text_is_asked_for_unless_hidden() {
        let config = |name: &str, thinking: bool| {
            generation(
                &resolve_model(name).unwrap(),
                Effort::High,
                false,
                false,
                thinking,
            )
            .unwrap()
        };
        assert_eq!(
            config("opus", true).anthropic_summarized_thinking,
            Some(true)
        );
        assert_eq!(config("opus", false).anthropic_summarized_thinking, None);
        assert_eq!(config("cc:opus", true).anthropic_summarized_thinking, None);
        for thinking in [true, false] {
            assert!(matches!(
                config("sol", thinking).reasoning,
                Some(ReasoningConfig::OpenAI { include_summaries, .. }) if include_summaries == thinking
            ));
            assert!(matches!(
                config("gemini", thinking).reasoning,
                Some(ReasoningConfig::Gemini { include_summaries, .. }) if include_summaries == thinking
            ));
            let summary = match config("openrouter:anthropic/claude-opus-5.5", thinking).reasoning {
                Some(ReasoningConfig::OpenRouter(reasoning)) => reasoning.summary,
                _ => panic!("OpenRouter's reasoning"),
            };
            assert_eq!(summary.is_some(), thinking);
        }
    }

    #[test]
    fn each_provider_gets_its_own_reasoning_fast_mode_and_cache() {
        let config = |name: &str, effort: Effort, fast: bool, cache_1h: bool| {
            generation(&resolve_model(name).unwrap(), effort, fast, cache_1h, false)
        };
        // Claude, by API key or in Claude Code, with adaptive thinking at the
        // effort, fast mode on Opus and Fable 5.2 but not Fable 5.1, the 1-hour
        // cache by API key only.
        for name in ["opus", "cc:opus", "fable", "cc:fable"] {
            let claude = config(name, Effort::Xhigh, true, true).unwrap();
            assert!(matches!(
                claude.reasoning,
                Some(ReasoningConfig::AnthropicAdaptive {
                    effort: Some(arko_ai::AnthropicReasoningEffort::XHigh)
                })
            ));
            assert_eq!(claude.anthropic_fast_mode, Some(true));
        }
        for name in ["claude-fable-5-1", "cc:claude-fable-5-1"] {
            assert!(config(name, Effort::High, true, false).is_err());
        }
        assert_eq!(
            config("opus", Effort::High, false, true)
                .unwrap()
                .claude_cache_ttl(),
            Some(AnthropicCacheTtl::OneHour)
        );
        // Claude Code passes the lifetime on, and chooses its own without one.
        assert_eq!(
            config("cc:opus", Effort::High, false, true)
                .unwrap()
                .claude_cache_ttl(),
            Some(AnthropicCacheTtl::OneHour)
        );
        assert_eq!(
            config("cc:opus", Effort::High, false, false)
                .unwrap()
                .claude_cache_ttl(),
            None
        );
        // OpenAI, with its reasoning and Fast tier.
        let sol = config("sol", Effort::Max, true, true).unwrap();
        assert!(matches!(
            sol.reasoning,
            Some(ReasoningConfig::OpenAI { .. })
        ));
        assert_eq!(sol.openai_service_tier, Some(OpenAIServiceTier::Fast));
        // The long cache is OpenAI's 12 hours, which the framework asks for
        // with an API key.
        assert_eq!(sol.long_prompt_cache, Some(true));
        // Gemini, with thinking levels and no fast mode.
        let level = |name: &str, effort: Effort| match config(name, effort, false, false)
            .unwrap()
            .reasoning
        {
            Some(ReasoningConfig::Gemini { thinking_level, .. }) => Some(thinking_level),
            _ => None,
        };
        assert_eq!(
            level("gemini", Effort::Xhigh),
            Some(GeminiThinkingLevel::High)
        );
        assert_eq!(
            level("gemini", Effort::Medium),
            Some(GeminiThinkingLevel::Medium)
        );
        assert_eq!(level("flash", Effort::Low), Some(GeminiThinkingLevel::Low));
        assert_eq!(
            level("helium", Effort::Minimal),
            Some(GeminiThinkingLevel::Minimal)
        );
        assert_eq!(
            level("flash", Effort::Minimal),
            Some(GeminiThinkingLevel::Low)
        );
        // Requests above the model's highest level use that level.
        for effort in [Effort::Xhigh, Effort::Max] {
            assert_eq!(level("neon", effort), Some(GeminiThinkingLevel::XHigh));
            assert_eq!(level("hydrogen", effort), Some(GeminiThinkingLevel::XHigh));
            assert_eq!(level("helium", effort), Some(GeminiThinkingLevel::XHigh));
            assert_eq!(level("carbon", effort), Some(GeminiThinkingLevel::High));
        }
        assert_eq!(
            level("gemini-3.8-flash", Effort::Xhigh),
            Some(GeminiThinkingLevel::High)
        );
        assert_eq!(
            level("gemini-3-pro-preview", Effort::Medium),
            Some(GeminiThinkingLevel::High),
            "Gemini 3 Pro has no medium"
        );
        assert_eq!(
            level("gemini-2.0-flash", Effort::High),
            None,
            "it doesn't think"
        );
        let error = config("gemini", Effort::High, true, false).unwrap_err();
        assert!(error.contains("no fast mode"), "{error}");
        // OpenRouter, with its own reasoning object and the 1-hour cache on Claude.
        let claude = config(
            "openrouter:anthropic/claude-opus-5.5",
            Effort::Xhigh,
            false,
            true,
        )
        .unwrap();
        assert!(matches!(
            &claude.reasoning,
            Some(ReasoningConfig::OpenRouter(reasoning)) if reasoning.effort == Some(ReasoningEffort::XHigh)
        ));
        assert_eq!(claude.claude_cache_ttl(), Some(AnthropicCacheTtl::OneHour));
        let other = config("openrouter:deepseek/deepseek-v4", Effort::High, false, true).unwrap();
        assert_eq!(other.anthropic_cache_ttl, None);
        let error =
            config("openrouter:deepseek/deepseek-v4", Effort::High, true, false).unwrap_err();
        assert!(error.contains(":nitro"), "{error}");
    }

    #[test]
    fn handovers_follow_the_model_s_limit_and_a_fallback_when_unknown() {
        assert_eq!(
            default_handover(
                &resolve_model("opus").unwrap(),
                None,
                &arko_ai::ChatGptWindows::default()
            ),
            950_000
        );
        assert_eq!(
            default_handover(
                &resolve_model("cc:fable").unwrap(),
                None,
                &arko_ai::ChatGptWindows::default()
            ),
            950_000
        );
        assert_eq!(
            default_handover(
                &resolve_model("sol").unwrap(),
                None,
                &arko_ai::ChatGptWindows::default()
            ),
            200_000
        );
        assert_eq!(
            default_handover(
                &resolve_model("gemini").unwrap(),
                None,
                &arko_ai::ChatGptWindows::default()
            ),
            200_000
        );
        // An OpenRouter model without its catalog has no known limit.
        assert_eq!(
            default_handover(
                &resolve_model("openrouter:x/y").unwrap(),
                None,
                &arko_ai::ChatGptWindows::default()
            ),
            UNKNOWN_LIMIT_HANDOVER
        );
        let mut small = resolve_model("openrouter:anthropic/claude-opus-5.5").unwrap();
        small.max_input_tokens = 200_000;
        assert_eq!(
            default_handover(&small, None, &arko_ai::ChatGptWindows::default()),
            160_000
        );
        small.max_input_tokens = 1_000_000;
        assert_eq!(
            default_handover(&small, None, &arko_ai::ChatGptWindows::default()),
            500_000,
            "Claude on OpenRouter"
        );
    }

    /// A session on `main` and `worker`, reaching OpenAI models over the
    /// ChatGPT login when one of them is one.
    fn settings(main: ModelSettings, worker: ModelSettings) -> Settings {
        let mut settings = Settings {
            handover_at: main.handover_at.unwrap_or(200_000),
            worker,
            max_workers: 4,
            ..Settings::for_test(std::path::Path::new("/work"), &main)
        };
        if settings.has_openai_model() {
            settings.openai_auth = Some(OpenAiAuth::ChatGpt);
        }
        settings
    }

    const CATALOG: &str = r#"{"data": [
        {"id": "anthropic/claude-opus-5.5", "context_length": 1000000,
         "supported_parameters": ["tools", "reasoning"],
         "pricing": {"prompt": "0.000005", "completion": "0.000025"}},
        {"id": "meta/small-model", "context_length": 128000,
         "supported_parameters": ["tools"],
         "pricing": {"prompt": "0.0000001", "completion": "0.0000002"}},
        {"id": "acme/no-tools", "context_length": 32000,
         "supported_parameters": ["temperature"],
         "pricing": {"prompt": "0", "completion": "0"}}
    ]}"#;

    #[test]
    fn openrouter_models_are_checked_and_sized_from_the_catalog() {
        let catalog = catalog(CATALOG);
        let mut session = settings(
            model("openrouter:anthropic/claude-opus-5.5"),
            model("openrouter:meta/small-model"),
        );
        let notes = apply_catalog(&mut session, Ok(&catalog), false, None).unwrap();
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(
            session.main.handover_at,
            Some(500_000),
            "Claude on OpenRouter"
        );
        assert_eq!(session.worker.handover_at, Some(102_400), "80% of 128k");
        assert_eq!(session.handover_at, 500_000);

        // --handover-at stands, up to 95% of what the model accepts.
        let mut session = settings(model("openrouter:meta/small-model"), model("opus"));
        session.main.handover_at = Some(100_000);
        apply_catalog(&mut session, Ok(&catalog), true, None).unwrap();
        assert_eq!(session.main.handover_at, Some(100_000));
        session.main.handover_at = Some(300_000);
        let notes = apply_catalog(&mut session, Ok(&catalog), true, None).unwrap();
        assert_eq!(session.main.handover_at, Some(121_600), "95% of 128k");
        assert_eq!(
            notes,
            [
                "openrouter:meta/small-model hands over at 121,600 tokens, the largest size Arko allows for its model."
            ]
        );

        // A slug the catalog doesn't list, or a model without tools, is
        // refused before the session starts.
        let mut session = settings(model("openrouter:acme/typo"), model("opus"));
        let error = apply_catalog(&mut session, Ok(&catalog), false, None).unwrap_err();
        assert!(
            error.contains("isn't in OpenRouter's model catalog"),
            "{error}"
        );
        let mut session = settings(model("openrouter:acme/no-tools"), model("opus"));
        let error = apply_catalog(&mut session, Ok(&catalog), false, None).unwrap_err();
        assert!(error.contains("doesn't take tool calls"), "{error}");

        // Offline, so the session starts, at the fallback, and says so.
        let mut session = settings(model("openrouter:meta/small-model"), model("opus"));
        let offline = "connection refused".to_string();
        let notes = apply_catalog(&mut session, Err(&offline), false, None).unwrap();
        assert_eq!(session.main.handover_at, Some(UNKNOWN_LIMIT_HANDOVER));
        assert!(
            notes[0].contains("Could not read OpenRouter's model catalog"),
            "{notes:?}"
        );
        assert!(notes[0].contains("100k tokens"), "{notes:?}");

        // Sessions without OpenRouter models aren't touched.
        let mut session = settings(model("opus"), model("cc:fable"));
        assert!(
            apply_catalog(&mut session, Ok(&catalog), false, None)
                .unwrap()
                .is_empty()
        );
        assert_eq!(session.main.handover_at, Some(950_000));
    }

    /// A session reaches OpenRouter only with the settings the file holds
    /// read. Without them, one that uses OpenRouter doesn't start, and one
    /// that doesn't gets no OpenRouter client, which a worker's model or a
    /// profile could use without the restrictions.
    #[test]
    fn an_unreadable_openrouter_file_keeps_openrouter_off() {
        let root = tempfile::tempdir().unwrap();
        let vars = |name: &str| match name {
            "ANTHROPIC_API_KEY" => Some("sk-ant-test".to_string()),
            "OPENROUTER_API_KEY" => Some("sk-or-test".to_string()),
            _ => None,
        };
        let ready = || {
            Ok(claude_code::Ready {
                path: "/bin/claude".into(),
                method: None,
                plan: None,
            })
        };
        let build = |session: &Settings| client_with(session, root.path(), vars, vec![], ready);
        let opus = settings(model("opus"), model("opus"));
        let on_openrouter = settings(model("openrouter:anthropic/claude-opus-5.5"), model("opus"));
        // Readable (or missing), so OpenRouter is there.
        assert!(
            build(&opus)
                .ok()
                .is_some_and(|client| client.has_provider(&Provider::OpenRouter))
        );
        std::fs::write(root.path().join(crate::openrouter::FILE), "{ oops").unwrap();
        // A session on Opus has no OpenRouter, and one on OpenRouter says why.
        let client = build(&opus).ok().expect("a session on Opus starts");
        assert!(!client.has_provider(&Provider::OpenRouter));
        assert!(client.has_provider(&Provider::Anthropic));
        match build(&on_openrouter) {
            Err(Failure::Other(error)) => {
                assert!(error.contains("openrouter.json can't be read"), "{error}")
            }
            _ => panic!("a session on OpenRouter needs the file read"),
        }
        // A file emptied or blanked, as a truncated write leaves it, is no
        // better, because it isn't "no settings".
        for text in ["", " \n "] {
            std::fs::write(root.path().join(crate::openrouter::FILE), text).unwrap();
            let client = build(&opus).ok().expect("a session on Opus starts");
            assert!(!client.has_provider(&Provider::OpenRouter), "{text:?}");
            assert!(
                matches!(build(&on_openrouter), Err(Failure::Other(_))),
                "{text:?}"
            );
        }
        // Fixed, so the client carries what the file says.
        std::fs::write(
            root.path().join(crate::openrouter::FILE),
            r#"{"provider": {"zdr": true}}"#,
        )
        .unwrap();
        assert!(
            build(&opus)
                .ok()
                .is_some_and(|client| client.has_provider(&Provider::OpenRouter))
        );
        assert!(build(&on_openrouter).is_ok());
    }

    /// The catalog is read from OpenRouter's public endpoint, where a local
    /// server stands in for it.
    #[tokio::test]
    async fn the_catalog_is_read_from_openrouter_and_offline_is_no_error() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0; 4096];
            let n = socket.read(&mut request).await.unwrap();
            let head = String::from_utf8_lossy(&request[..n]).to_string();
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{CATALOG}",
                CATALOG.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
            head
        });
        let temp = tempfile::tempdir().unwrap();
        let mut session = settings(model("openrouter:meta/small-model"), model("opus"));
        let notes = check_openrouter(&mut session, false, temp.path(), Some(&url))
            .await
            .unwrap();
        assert!(notes.is_empty(), "{notes:?}");
        assert_eq!(session.main.handover_at, Some(102_400));
        let head = server.await.unwrap();
        assert!(
            head.starts_with("GET /api/v1/models?supported_parameters=tools "),
            "{head}"
        );
        assert!(
            !head.to_ascii_lowercase().contains("authorization"),
            "no key is sent: {head}"
        );

        // Nothing listens here.
        let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api/v1", closed.local_addr().unwrap());
        drop(closed);
        let mut session = settings(model("openrouter:meta/small-model"), model("opus"));
        let notes = check_openrouter(&mut session, false, temp.path(), Some(&url))
            .await
            .unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("(it couldn't be reached)"), "{notes:?}");
    }

    #[test]
    fn plan_usage_names_its_plan() {
        let window = |percent: f64, minutes: u64| arko_ai::PlanUsageWindow {
            used_percent: percent,
            window_minutes: Some(minutes),
            ..Default::default()
        };
        let claude = PlanUsage {
            plan: Some(SubscriptionPlan::ClaudeCode),
            primary: Some(window(12.4, 300)),
            secondary: Some(window(3.0, 10_080)),
            ..Default::default()
        };
        assert_eq!(
            plan_usage_text(&claude).as_deref(),
            Some("Claude plan 5 h 12%, 7 d 3%")
        );
        let chatgpt = PlanUsage {
            plan: Some(SubscriptionPlan::ChatGpt),
            secondary: Some(window(40.0, 10_080)),
            ..Default::default()
        };
        assert_eq!(
            plan_usage_text(&chatgpt).as_deref(),
            Some("ChatGPT plan 7 d 40%")
        );
        assert_eq!(plan_usage_text(&PlanUsage::default()), None);
        // The same windows as data, for the status.
        let windows = plan_windows(&claude);
        assert_eq!(
            windows
                .iter()
                .map(|window| (window.label.as_str(), window.used_percent))
                .collect::<Vec<_>>(),
            [("5 h", 12.4), ("7 d", 3.0)]
        );
        assert!(plan_windows(&PlanUsage::default()).is_empty());
    }

    /// A Claude account's extra usage shows beside the plan windows when it is
    /// on, with its amounts in the currency's decimal places, and says nothing
    /// when it is off or not known.
    #[test]
    fn extra_usage_shows_beside_the_claude_windows_when_it_is_on() {
        let line = |extra: Option<arko_ai::ExtraUsage>| {
            let window = |percent: f64, minutes: u64| arko_ai::PlanUsageWindow {
                used_percent: percent,
                window_minutes: Some(minutes),
                ..Default::default()
            };
            plan_usage_text(&PlanUsage {
                plan: Some(SubscriptionPlan::ClaudeCode),
                primary: Some(window(12.0, 300)),
                secondary: Some(window(71.0, 10_080)),
                extra_usage: extra,
                ..Default::default()
            })
            .unwrap()
        };
        let extra = |enabled, in_use| arko_ai::ExtraUsage {
            enabled,
            in_use,
            ..Default::default()
        };
        let amounts = |used, limit, currency: &str, places| arko_ai::ExtraUsage {
            used_credits: Some(used),
            monthly_limit: limit,
            currency: Some(currency.into()),
            decimal_places: Some(places),
            ..extra(Some(true), true)
        };
        let windows = "Claude plan 5 h 12%, 7 d 71%";
        assert_eq!(line(None), windows);
        assert_eq!(line(Some(extra(Some(false), false))), windows);
        assert_eq!(line(Some(extra(None, false))), windows);
        assert_eq!(
            line(Some(extra(Some(true), false))),
            format!("{windows}, extra usage on")
        );
        assert_eq!(
            line(Some(extra(Some(true), true))),
            format!("{windows}, extra usage in use")
        );
        assert_eq!(
            line(Some(amounts(27_140.0, Some(50_000.0), "USD", 2))),
            format!("{windows}, extra usage $271.40 of $500.00")
        );
        assert_eq!(
            line(Some(amounts(27_140.0, None, "USD", 2))),
            format!("{windows}, extra usage $271.40 used")
        );
        // Another currency, with no decimal places, is named after the amounts.
        assert_eq!(
            line(Some(amounts(3_500.0, Some(10_000.0), "JPY", 0))),
            format!("{windows}, extra usage 3500 of 10000 JPY")
        );
        // The status line labels the amounts.
        assert_eq!(
            extra_usage_figure(&amounts(27_140.0, Some(50_000.0), "USD", 2)).as_deref(),
            Some("extra usage: $271.40 of $500.00")
        );
        assert_eq!(
            extra_usage_figure(&amounts(27_140.0, None, "USD", 2)).as_deref(),
            Some("extra usage: $271.40 used")
        );
        assert_eq!(
            extra_usage_figure(&extra(Some(true), false)).as_deref(),
            Some("extra usage on")
        );
        assert_eq!(extra_usage_figure(&extra(Some(false), false)), None);
    }

    /// The status line's credits have two decimals at most, keep a balance
    /// that isn't a number as the backend wrote it, and stay words when
    /// they are unlimited or have no balance.
    #[test]
    fn the_status_line_rounds_the_credits_to_two_decimals() {
        let credits = |balance: Option<&str>| arko_ai::PlanCredits {
            has_credits: true,
            unlimited: false,
            balance: balance.map(str::to_string),
        };
        let figure = |credits| credits_figure(&credits);
        assert_eq!(
            figure(credits(Some("12.503417"))).as_deref(),
            Some("credits: 12.50")
        );
        assert_eq!(
            figure(credits(Some(" 0.996 "))).as_deref(),
            Some("credits: 1.00")
        );
        assert_eq!(
            figure(credits(Some("12"))).as_deref(),
            Some("credits: 12.00")
        );
        assert_eq!(
            figure(credits(Some("about 12"))).as_deref(),
            Some("credits: about 12")
        );
        assert_eq!(
            figure(credits(Some("NaN"))).as_deref(),
            Some("credits: NaN")
        );
        assert_eq!(figure(credits(Some(""))).as_deref(), Some("has credits"));
        assert_eq!(figure(credits(None)).as_deref(), Some("has credits"));
        let unlimited = arko_ai::PlanCredits {
            unlimited: true,
            ..credits(Some("5"))
        };
        assert_eq!(figure(unlimited).as_deref(), Some("unlimited credits"));
        let none = arko_ai::PlanCredits {
            has_credits: false,
            ..credits(Some("0"))
        };
        assert_eq!(figure(none), None);
        // The line of `/cost` and the page keeps the balance as it came.
        assert_eq!(
            credits_text(&credits(Some("12.503417"))).as_deref(),
            Some("credits left 12.503417")
        );
    }

    #[test]
    fn a_plan_window_is_named_by_its_length() {
        for (minutes, name) in [
            (300, "5 h"),
            (10_080, "7 d"),
            (43_200, "30 d"),
            (90, "90 min"),
        ] {
            assert_eq!(window_name(Some(minutes), "?"), name, "{minutes}");
        }
        assert_eq!(window_name(None, "5 h"), "5 h");
        // The status line and the status give a long window the same name.
        let chatgpt = PlanUsage {
            plan: Some(SubscriptionPlan::ChatGpt),
            secondary: Some(arko_ai::PlanUsageWindow {
                used_percent: 43.0,
                window_minutes: Some(43_200),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(
            plan_usage_text(&chatgpt).as_deref(),
            Some("ChatGPT plan 30 d 43%")
        );
        assert_eq!(plan_windows(&chatgpt)[0].label, "30 d");
    }

    /// What `client_with` needs when nothing is set, Claude Code is
    /// installed, and the ChatGPT login is a file that isn't there.
    fn need(session: &Settings, vars: &[(&str, &str)]) -> Option<Need> {
        let vars: Vec<(String, String)> = vars
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        let lookup = |name: &str| {
            vars.iter()
                .find(|(set, _)| set == name)
                .map(|(_, value)| value.clone())
        };
        let ready = || {
            Ok(claude_code::Ready {
                path: "/bin/claude".into(),
                method: Some("claude.ai".into()),
                plan: Some("max".into()),
            })
        };
        match client_with(
            session,
            no_root(),
            lookup,
            vec!["/no/such/auth.json".into()],
            ready,
        ) {
            Ok(_) => None,
            Err(Failure::Need(need)) => Some(need),
            Err(Failure::Other(error)) => panic!("{error}"),
        }
    }

    /// A session asks for the credential each model needs.
    #[tokio::test]
    async fn each_model_asks_for_its_own_credential() {
        let gemini = settings(model("gemini"), model("gemini"));
        assert_eq!(
            need(&gemini, &[("ANTHROPIC_API_KEY", "sk-ant-1")]),
            Some(Need::GeminiKey {
                model: "gemini-4-carbon".into()
            })
        );
        assert_eq!(need(&gemini, &[("GEMINI_API_KEY", "AIza1")]), None);
        assert_eq!(need(&gemini, &[("GOOGLE_API_KEY", "AIza1")]), None);

        let openrouter = settings(model("opus"), model("openrouter:x/y"));
        assert_eq!(
            need(&openrouter, &[("ANTHROPIC_API_KEY", "sk-ant-1")]),
            Some(Need::OpenRouterKey {
                model: "openrouter:x/y".into()
            })
        );
        assert_eq!(
            need(&openrouter, &[]),
            Some(Need::AnthropicKey {
                model: "claude-opus-5-5".into()
            }),
            "the main model's first"
        );

        // The API key, never the ChatGPT login, and the other way round.
        let mut sol = settings(model("sol"), model("sol"));
        sol.openai_auth = Some(OpenAiAuth::ApiKey);
        let login = [
            ("OPENAI_OAUTH_ACCESS_TOKEN", "access"),
            ("OPENAI_OAUTH_ACCOUNT_ID", "account"),
        ];
        assert_eq!(
            need(&sol, &login),
            Some(Need::OpenAiKey {
                model: "gpt-6.2-sol".into()
            })
        );
        let both = [login[0], login[1], ("OPENAI_API_KEY", "sk-proj-1")];
        let lookup = |name: &str| {
            both.iter()
                .find(|(set, _)| *set == name)
                .map(|(_, value)| value.to_string())
        };
        // With both, the client reaches both ways, and the session's way is
        // the default.
        let build = |session: &Settings, lookup: &dyn Fn(&str) -> Option<String>| {
            client_with(session, no_root(), lookup, vec![], || {
                Err(claude_code::Problem::Missing)
            })
            .ok()
            .unwrap()
        };
        let routes = |client: &LLMClient| {
            (
                client.openai_default_route(),
                client.has_openai_route(OpenAIRoute::ChatGpt),
                client.has_openai_route(OpenAIRoute::ApiKey),
            )
        };
        let client = build(&sol, &lookup);
        assert_eq!(routes(&client), (Some(OpenAIRoute::ApiKey), true, true));
        assert!(!client.uses_chatgpt_oauth(&resolve_model("sol").unwrap()));
        sol.openai_auth = Some(OpenAiAuth::ChatGpt);
        let client = build(&sol, &lookup);
        assert_eq!(routes(&client), (Some(OpenAIRoute::ChatGpt), true, true));
        assert!(client.uses_chatgpt_oauth(&resolve_model("sol").unwrap()));
        // A session without OpenAI models takes the way there is, the login
        // first, and keeps its own, also when its credential is gone.
        let mut opus = settings(model("opus"), model("opus"));
        opus.openai_auth = None;
        let with_claude = |name: &str| match name {
            "ANTHROPIC_API_KEY" => Some("sk-ant-1".to_string()),
            name => lookup(name),
        };
        assert_eq!(
            routes(&build(&opus, &with_claude)),
            (Some(OpenAIRoute::ChatGpt), true, true)
        );
        opus.openai_auth = Some(OpenAiAuth::ApiKey);
        assert_eq!(
            routes(&build(&opus, &with_claude)),
            (Some(OpenAIRoute::ApiKey), true, true)
        );
        let claude_and_login = |name: &str| match name {
            "OPENAI_API_KEY" => None,
            name => with_claude(name),
        };
        assert_eq!(
            routes(&build(&opus, &claude_and_login)),
            (Some(OpenAIRoute::ApiKey), true, false)
        );
        opus.openai_auth = None;
        assert_eq!(
            routes(&build(&opus, &claude_and_login)),
            (Some(OpenAIRoute::ChatGpt), true, false)
        );
        assert!(matches!(
            need(&sol, &[("OPENAI_API_KEY", "sk-proj-1")]),
            Some(Need::ChatGptLogin { .. })
        ));
        // Sessions from before the choice used the login.
        sol.openai_auth = None;
        assert!(matches!(
            need(&sol, &[("OPENAI_API_KEY", "sk-proj-1")]),
            Some(Need::ChatGptLogin { .. })
        ));

        // Claude Code takes no key, but must be installed and signed in.
        let cc = settings(model("cc:opus"), model("cc:fable"));
        assert_eq!(need(&cc, &[]), None);
        let missing = client_with(
            &cc,
            no_root(),
            |_| None,
            vec![],
            || Err(claude_code::Problem::Missing),
        );
        assert!(matches!(
            missing,
            Err(Failure::Need(Need::ClaudeCode { problem: claude_code::Problem::Missing, ref model })) if model == "cc:claude-opus-5-5"
        ));
    }

    /// A session on the ChatGPT login signs in with every login of the
    /// list, in its order, leaving out one that doesn't work.
    #[tokio::test]
    async fn the_session_signs_in_with_every_chatgpt_login_in_order() {
        let temp = tempfile::tempdir().unwrap();
        let login = |folder: &str, account: &str| {
            let path = temp.path().join(folder).join("auth.json");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                format!(r#"{{"tokens": {{"access_token": "access", "account_id": "{account}"}}}}"#),
            )
            .unwrap();
            path
        };
        let (first, second) = (login("first", "account-1"), login("second", "account-2"));
        let mut sol = settings(model("sol"), model("sol"));
        sol.openai_auth = Some(OpenAiAuth::ChatGpt);
        let labels = |paths: Vec<PathBuf>| {
            let client = client_with(
                &sol,
                no_root(),
                |_| None,
                paths,
                || Err(claude_code::Problem::Missing),
            )
            .ok()
            .unwrap();
            client
                .chatgpt_accounts()
                .unwrap()
                .accounts()
                .iter()
                .map(|account| account.label().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels(vec![first.clone(), second.clone()]),
            ["first", "second"]
        );
        assert_eq!(
            labels(vec![second.clone(), first.clone()]),
            ["second", "first"]
        );
        // One that is missing is left out while another works.
        let missing = temp.path().join("none").join("auth.json");
        assert_eq!(labels(vec![missing, first]), ["first"]);
    }

    #[test]
    fn openai_prefixes_round_trip_and_override_the_default() {
        for model in Model::list(Provider::OpenAI) {
            for way in [OpenAiAuth::ApiKey, OpenAiAuth::ChatGpt] {
                let name = format!("{}{}", way.prefix(), model.id);
                let routed = resolve_model(&name).unwrap();
                assert_eq!(routed.openai_route, Some(way.route()));
                assert_eq!(model_name(&routed), name);
                assert_eq!(
                    model_name(&resolve_model(&short_model_name(&name)).unwrap()),
                    name
                );
            }
        }
        for bad in [
            "openai:opus",
            "chatgpt:cc:opus",
            "chatgpt:openai:sol",
            "openai:",
        ] {
            assert!(resolve_model(bad).is_err(), "{bad}");
        }
        for (name, default, billed) in [
            ("openai:sol", OpenAiAuth::ChatGpt, true),
            ("chatgpt:sol", OpenAiAuth::ApiKey, false),
        ] {
            let sol = resolve_model(name).unwrap();
            assert_eq!(plan_of(&sol, Some(default)).is_none(), billed);
            assert_eq!(takes_long_cache(&sol, Some(default)), billed);
            assert_eq!(
                crate::agents::configured_handover(&sol, Some(default)),
                crate::agents::configured_handover(
                    &resolve_model("sol").unwrap(),
                    way_of(&sol, None)
                )
            );
            let nano = resolve_model(&name.replace("sol", "gpt-5.4-nano-2026-03-17")).unwrap();
            assert_eq!(check_openai_fast(&nano, Some(default)).is_err(), billed);
        }
    }

    #[test]
    fn an_openai_api_key_session_refuses_fast_mode_where_openai_has_none() {
        let mut fast = model("gpt-5.4-nano-2026-03-17");
        fast.fast = true;
        let mut session = settings(fast, model("opus"));
        assert!(
            check_openai_choices(&session).is_ok(),
            "ChatGPT: arko checks"
        );
        session.openai_auth = Some(OpenAiAuth::ApiKey);
        let error = check_openai_choices(&session).unwrap_err();
        assert!(error.contains("no Fast mode with an API key"), "{error}");
        let mut sol = model("sol");
        sol.fast = true;
        session.main = sol;
        assert!(check_openai_choices(&session).is_ok());
        let mut terra = model("terra");
        terra.fast = true;
        session.main = terra;
        assert!(check_openai_choices(&session).is_ok());
    }

    fn last(main: &str, worker: Option<&str>) -> Option<LastModels> {
        Some(LastModels {
            main: main.into(),
            worker: worker.map(String::from),
            efforts: Default::default(),
        })
    }

    /// The last session's models come first while their credentials are
    /// there, else the credentials decide, and the reason says why.
    #[test]
    fn the_last_session_s_models_are_the_default_while_they_can_run() {
        let have_all = |_: &str| None;
        let by_key = Some(("claude-opus-5-5", "ANTHROPIC_API_KEY is set"));
        // No last session, so the credentials decide.
        let default = choose_default(None, have_all, by_key).unwrap();
        assert_eq!(default.main, "claude-opus-5-5");
        assert_eq!(default.reason, None);
        assert_eq!(choose_default(None, have_all, None), None);

        let missing_openai =
            |name: &str| matches!(name, "sol" | "chatgpt:sol").then(|| "a ChatGPT login".into());
        let fallback = choose_default(last("sol", None), missing_openai, by_key).unwrap();
        assert_eq!(fallback.main, "claude-opus-5-5");
        assert!(fallback.reason.unwrap().contains("a ChatGPT login"));
        let workers = choose_default(last("opus", Some("sol")), missing_openai, by_key).unwrap();
        assert_eq!(workers.worker, None);
        assert!(workers.reason.unwrap().contains("a ChatGPT login"));
        let on_key = Some(("gpt-6.2-sol", "an API key is set"));
        let kept = choose_default(last("chatgpt:sol", None), missing_openai, on_key).unwrap();
        assert_eq!(kept.main, "chatgpt:sol");
        let workers = choose_default(
            last("openai:sol", Some("chatgpt:sol")),
            missing_openai,
            on_key,
        )
        .unwrap();
        assert_eq!(workers.worker.as_deref(), Some("chatgpt:sol"));

        // The last models, workers included.
        let default = choose_default(
            last("cc:claude-opus-5-5", Some("gemini-3.8-flash")),
            have_all,
            by_key,
        )
        .unwrap();
        assert_eq!(default.main, "cc:claude-opus-5-5");
        assert_eq!(default.worker.as_deref(), Some("gemini-3.8-flash"));
        assert_eq!(default.reason, None);

        // The workers' credential is gone, so they run on the main model.
        let no_gemini = |name: &str| {
            name.starts_with("gemini")
                .then(|| "GEMINI_API_KEY".to_string())
        };
        let default = choose_default(
            last("cc:claude-opus-5-5", Some("gemini-3.8-flash")),
            no_gemini,
            by_key,
        )
        .unwrap();
        assert_eq!(default.worker, None);
        assert_eq!(
            default.reason.as_deref(),
            Some(
                "Your last session's workers ran gemini-3.8-flash, which needs GEMINI_API_KEY, so they run cc:claude-opus-5-5 now."
            )
        );

        // The main model's credential is gone, so the credentials decide, and
        // the note says why.
        let default = choose_default(last("gemini-3.8-flash", None), no_gemini, by_key).unwrap();
        assert_eq!(default.main, "claude-opus-5-5");
        assert_eq!(
            default.reason.as_deref(),
            Some("Your last session ran gemini-3.8-flash, which needs GEMINI_API_KEY.")
        );
        // ...and without any other credential it stays, so the setup screen
        // asks for exactly what it needs.
        let default = choose_default(last("gemini-3.8-flash", None), no_gemini, None).unwrap();
        assert_eq!(default.main, "gemini-3.8-flash");
        assert_eq!(default.reason, None);
    }

    /// Claude Code, signed in, comes before an Anthropic API key, and one not
    /// signed in comes last, after every key.
    #[test]
    fn the_claude_plan_comes_first_and_a_signed_out_claude_code_last() {
        let first = |have: Credentials| first_by_credentials(have).map(|(model, _)| model);
        let key = Credentials {
            anthropic: true,
            ..Credentials::default()
        };
        assert_eq!(first(key), Some("claude-opus-5-5"));
        assert_eq!(
            first(Credentials {
                claude_code: Some(true),
                ..key
            }),
            Some("cc:claude-opus-5-5")
        );
        assert_eq!(
            first(Credentials {
                claude_code: Some(false),
                ..key
            }),
            Some("claude-opus-5-5")
        );
        assert_eq!(
            first(Credentials {
                claude_code: Some(false),
                ..Credentials::default()
            }),
            Some("cc:claude-opus-5-5")
        );
        assert_eq!(
            first(Credentials {
                chatgpt: true,
                openai: true,
                ..Credentials::default()
            }),
            Some("gpt-6.2-sol")
        );
        assert_eq!(
            first(Credentials {
                gemini: true,
                ..Credentials::default()
            }),
            Some("gemini-4-carbon")
        );
        let agy = Credentials {
            antigravity: Some("agy:gemini-4-neon"),
            ..Credentials::default()
        };
        assert_eq!(first(agy), Some("agy:gemini-4-neon"));
        assert_eq!(
            first(Credentials {
                gemini: true,
                ..agy
            }),
            Some("gemini-4-carbon")
        );
        assert_eq!(first(Credentials::default()), None);
    }

    #[test]
    fn a_model_left_out_after_a_failed_sign_in_check_says_why() {
        let agy = "agy:gemini-4-neon";
        let sol = "gpt-6.2-sol";
        let reason = "Couldn't check Antigravity sign-in. The CLI closed before opening a session.";
        let choose = |main: &str, worker: Option<&str>| {
            let last = LastModels {
                main: main.to_string(),
                worker: worker.map(str::to_string),
                efforts: Default::default(),
            };
            choose_default(
                Some(last),
                |name| (name == agy).then(|| reason.to_string()),
                Some((sol, "an API key is set")),
            )
            .unwrap()
        };
        assert_eq!(
            choose(agy, None).reason.unwrap(),
            format!("Your last session ran {agy}. {reason}")
        );
        assert_eq!(
            choose(sol, Some(agy)).reason.unwrap(),
            format!("Your last session's workers ran {agy}. {reason} They run {sol} now.")
        );
    }

    /// In an app that doesn't run `agy:` models, the last session's `agy:`
    /// model isn't the default, and without another credential there is none.
    #[test]
    fn an_app_without_antigravity_takes_no_agy_model_by_default() {
        let agy = "agy:gemini-4-neon";
        let sol = "gpt-6.2-sol";
        let cant = antigravity::UNSUPPORTED_HOST;
        assert_eq!(missing_in_app(agy, None, false).as_deref(), Some(cant));
        assert_ne!(missing_in_app(agy, None, true).as_deref(), Some(cant));
        let missing = |name: &str| missing_in_app(name, None, false).filter(|_| name == agy);
        let default = choose_default(last(agy, None), missing, Some((sol, "an API key is set")));
        assert_eq!(
            default.map(|default| (default.main, default.reason)),
            Some((
                sol.to_string(),
                Some(format!("Your last session ran {agy}. {cant}"))
            ))
        );
        let workers = choose_default(last(sol, Some(agy)), missing, None).unwrap();
        assert_eq!(
            (workers.worker, workers.reason),
            (
                None,
                Some(format!(
                    "Your last session's workers ran {agy}. {cant} They run {sol} now."
                ))
            )
        );
        assert_eq!(choose_default(last(agy, None), missing, None), None);
    }

    #[test]
    fn the_last_session_s_models_are_kept_in_arko_s_folder() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(LastModels::load(root.path()), None);
        let mut session = settings(model("cc:opus"), model("cc:opus"));
        LastModels::remember(root.path(), &session).unwrap();
        let models = |root: &Path| {
            let last = LastModels::load(root);
            last.map(|last| (last.main, last.worker))
        };
        assert_eq!(
            models(root.path()),
            Some(("cc:claude-opus-5-5".to_string(), None))
        );
        session.worker = model("flash");
        LastModels::remember(root.path(), &session).unwrap();
        assert_eq!(
            models(root.path()),
            Some((
                "cc:claude-opus-5-5".to_string(),
                Some("gemini-4-hydrogen".to_string())
            ))
        );
        std::fs::write(root.path().join(LAST_MODELS_FILE), "not json").unwrap();
        assert_eq!(
            LastModels::load(root.path()),
            None,
            "a damaged file is no default"
        );
    }

    /// The effort each model last ran at is kept with the last models,
    /// for the main agent's model, the workers' when it differs, and a model
    /// switched to later. Only an effort the model still takes comes back.
    #[test]
    fn the_effort_each_model_last_ran_at_is_kept() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        assert_eq!(LastModels::effort_of(root, "opus"), None);
        let mut session = settings(model("opus"), model("flash"));
        session.main.effort = Effort::High;
        session.worker.effort = Effort::Low;
        LastModels::remember(root, &session).unwrap();
        // Any name the model goes by finds it.
        assert_eq!(LastModels::effort_of(root, "opus"), Some(Effort::High));
        assert_eq!(
            LastModels::effort_of(root, "claude-opus-5-5"),
            Some(Effort::High)
        );
        assert_eq!(LastModels::effort_of(root, "flash"), Some(Effort::Low));
        assert_eq!(LastModels::effort_of(root, "sol"), None, "never run");
        // A switch keeps the effort chosen, and the others stay.
        let sol = resolve_model("sol").unwrap();
        LastModels::remember_effort(root, &sol, Effort::Max).unwrap();
        assert_eq!(LastModels::effort_of(root, "sol"), Some(Effort::Max));
        assert_eq!(LastModels::effort_of(root, "opus"), Some(Effort::High));
        // The next session's models keep what was kept for the others.
        let mut next = settings(model("luna"), model("luna"));
        next.main.effort = Effort::Medium;
        LastModels::remember(root, &next).unwrap();
        assert_eq!(LastModels::effort_of(root, "luna"), Some(Effort::Medium));
        assert_eq!(LastModels::effort_of(root, "sol"), Some(Effort::Max));
        // An effort a model doesn't take (or one made up) isn't offered.
        let file = std::fs::read_to_string(root.join(LAST_MODELS_FILE)).unwrap();
        let file = file
            .replace("\"gpt-6.2-sol\": \"max\"", "\"gpt-6.2-sol\": \"extreme\"")
            .replace(
                "\"gemini-4-hydrogen\": \"low\"",
                "\"gemini-4-hydrogen\": \"max\"",
            );
        std::fs::write(root.join(LAST_MODELS_FILE), file).unwrap();
        assert_eq!(LastModels::effort_of(root, "sol"), None);
        assert_eq!(
            LastModels::effort_of(root, "flash"),
            providers_takes_max("flash")
        );
        // Before any session kept its models, a switch keeps nothing.
        let empty = tempfile::tempdir().unwrap();
        LastModels::remember_effort(empty.path(), &sol, Effort::High).unwrap();
        assert_eq!(LastModels::load(empty.path()), None);
        // An older file without efforts still loads.
        std::fs::write(root.join(LAST_MODELS_FILE), r#"{"main": "opus"}"#).unwrap();
        assert_eq!(LastModels::effort_of(root, "opus"), None);
        assert_eq!(LastModels::load(root).unwrap().main, "opus");
    }

    /// `max` as `model` takes it, or none.
    fn providers_takes_max(model: &str) -> Option<Effort> {
        let model = resolve_model(model).unwrap();
        efforts(&model)
            .contains(&Effort::Max)
            .then_some(Effort::Max)
    }

    /// A ledger entry of `agent`'s, with `api` dollars at API prices, of which
    /// `billed` were billed (0 on a plan).
    fn call(
        agent: &str,
        input: usize,
        output: usize,
        api: f64,
        billed: f64,
    ) -> arko_workflows::budget::CostEntry {
        let usage = UsageInfo {
            input_tokens: input,
            output_tokens: output,
            total_cost: api,
            billing: if billed == 0.0 && api > 0.0 {
                BillingKind::Subscription
            } else {
                BillingKind::Metered
            },
            billed_cost: Some(billed),
            ..UsageInfo::default()
        };
        arko_workflows::budget::CostEntry {
            amount: billed,
            source: CostSource::Agent {
                agent_name: agent.into(),
                usage: Box::new(usage),
            },
            timestamp: chrono::Utc::now(),
            metadata: None,
        }
    }

    /// A plan's usage with the windows `(label, percent used)`.
    fn plan_status_of(plan: &str, windows: &[(&str, f64)]) -> crate::remote::PlanStatus {
        crate::remote::PlanStatus {
            plan: plan.to_string(),
            windows: windows
                .iter()
                .map(|(label, used_percent)| crate::remote::PlanWindow {
                    label: label.to_string(),
                    used_percent: *used_percent,
                    resets_at: None,
                })
                .collect(),
            credits: None,
            set_aside: 0,
            extra_usage: None,
            text: String::new(),
        }
    }

    fn report(
        session: &Settings,
        entries: Vec<arko_workflows::budget::CostEntry>,
    ) -> Vec<(bool, String)> {
        report_with_runs(session, entries, &[])
    }

    /// [`report`] with the main agent's runs `runs`.
    fn report_with_runs(
        session: &Settings,
        entries: Vec<arko_workflows::budget::CostEntry>,
        runs: &[RunCost],
    ) -> Vec<(bool, String)> {
        let plans = [
            plan_status_of("Claude plan", &[("5 h", 12.0), ("7 d", 3.0)]),
            plan_status_of("ChatGPT plan", &[("7 d", 40.0)]),
        ];
        // (Each line indented by its level.)
        cost_report(&CostLedger { entries }, session, runs, &plans)
            .into_iter()
            .map(|line| (line.detail, line.indented()))
            .collect()
    }

    /// A run's line says its tokens (the cached part of the input too) and,
    /// per token, what it billed, or on a plan, that it ran there and what
    /// it would cost at API prices. A run that reported no tokens has none.
    #[test]
    fn a_runs_usage_reads_in_a_line_as_the_cost_does() {
        let usage = |input, cached, output, cost: f64, billing| UsageInfo {
            input_tokens: input,
            output_tokens: output,
            cached_tokens: cached,
            total_cost: cost,
            billing,
            billed_cost: Some(if billing == BillingKind::Subscription {
                0.0
            } else {
                cost
            }),
            ..UsageInfo::default()
        };
        let metered = usage(55_000, Some(20_000), 2_500, 0.3, BillingKind::Metered);
        assert_eq!(
            run_usage_line("r2", &metered, &Provider::Anthropic).as_deref(),
            Some("r2 used 55k input (20k cached) and 2.5k output tokens, $0.30.")
        );
        let plan = usage(
            120_000,
            Some(100_000),
            8_000,
            3.0,
            BillingKind::Subscription,
        );
        for (provider, name) in [
            (Provider::ClaudeCode, "Claude"),
            (Provider::OpenAI, "ChatGPT"),
        ] {
            assert_eq!(
                run_usage_line("r1", &plan, &provider),
                Some(format!(
                    "r1 ran on the {name} plan, so nothing was billed per token. It used 120k input (100k cached) and 8k output tokens, ≈ $3.00 at API prices."
                )),
            );
        }
        // A short run's tokens are told whole.
        let short = usage(10, None, 5, 0.0, BillingKind::Metered);
        assert_eq!(
            run_usage_line("r3", &short, &Provider::OpenAI).as_deref(),
            Some("r3 used 10 input and 5 output tokens, $0.00.")
        );
        assert_eq!(
            run_usage_line("r4", &UsageInfo::default(), &Provider::OpenAI),
            None
        );
    }

    /// A week of work on a plan reads in the largest unit, with its dollars
    /// grouped by thousands, and each line sits one level in under the line
    /// it belongs to.
    #[test]
    fn a_big_cost_reads_as_people_read_it() {
        let share = |billed, api, input, output, plan| CostShare {
            billed,
            api,
            input,
            output,
            plan,
        };
        let main = share(
            0.0,
            3_807.05,
            11_100_000_000,
            1_800_000,
            Some("Claude plan"),
        );
        let workers = share(0.0, 200.0, 51_855_000, 31_000_000, Some("Claude plan"));
        let plans = [plan_status_of("Claude plan", &[("7 d", 95.0)])];
        let lines = cost_lines(&[main], &[workers], &plans);
        assert_eq!(
            lines.iter().map(CostLine::indented).collect::<Vec<_>>(),
            [
                "$0.00 billed in this session · 11.2B input and 32.8M output tokens",
                "  ≈ $4,007.05 at API prices, which the Claude plan covers",
                "    the workers' share ≈ $200.00 at API prices · 51.9M input and 31M output tokens",
                "  95% of the Claude plan's week used",
            ]
        );
        assert_eq!(
            lines.iter().map(|line| line.level).collect::<Vec<_>>(),
            [0, 1, 2, 1]
        );
        // Billed per token, its dollars are grouped too.
        let billed = share(1_234.5, 1_234.5, 940_300, 8_200, None);
        let lines = cost_lines(
            std::slice::from_ref(&billed),
            std::slice::from_ref(&billed),
            &[],
        );
        assert_eq!(
            lines.iter().map(CostLine::indented).collect::<Vec<_>>(),
            [
                "$2,469.00 billed in this session · 1.9M input and 16.4k output tokens",
                "  the workers' share is $1,234.50 · 940k input and 8.2k output tokens",
            ]
        );
        // A run's own line reads the same way.
        let usage = UsageInfo {
            input_tokens: 2_400_000,
            output_tokens: 940_300,
            cached_tokens: Some(2_000_000),
            total_cost: 1_500.0,
            billing: BillingKind::Metered,
            billed_cost: Some(1_500.0),
            ..UsageInfo::default()
        };
        assert_eq!(
            run_usage_line("r9", &usage, &Provider::Anthropic).as_deref(),
            Some("r9 used 2.4M input (2M cached) and 940k output tokens, $1,500.00.")
        );
    }

    /// A plan's usage is a sentence, with its windows by length, and its
    /// credits, extra usage, and logins set aside after them.
    #[test]
    fn a_plans_usage_reads_as_a_sentence() {
        let used =
            |windows: &[(&str, f64)]| plan_used_words(&plan_status_of("Claude plan", windows));
        assert_eq!(used(&[("7 d", 95.0)]), "95% of the Claude plan's week used");
        assert_eq!(
            used(&[("5 h", 12.0), ("7 d", 3.4)]),
            "12% of the Claude plan's 5 hours used and 3% of its week used"
        );
        assert_eq!(
            used(&[("1 h", 50.0), ("1 d", 10.0), ("90 min", 1.0), ("2 d", 20.0)]),
            "50% of the Claude plan's hour used, 10% of its day used, 1% of its 90 minutes used, and 20% of its 2 days used"
        );
        let mut status = plan_status_of("ChatGPT plan", &[("5 h", 12.0), ("7 d", 40.0)]);
        status.credits = Some(arko_ai::PlanCredits {
            has_credits: true,
            unlimited: false,
            balance: Some("12.50".into()),
        });
        status.set_aside = 1;
        assert_eq!(
            plan_used_words(&status),
            "12% of the ChatGPT plan's 5 hours used and 40% of its week used, credits left 12.50, 1 set aside"
        );
        let mut status = plan_status_of("Claude plan", &[("7 d", 3.0)]);
        status.extra_usage = Some(arko_ai::ExtraUsage {
            enabled: Some(true),
            used_credits: Some(1_127_140.0),
            monthly_limit: Some(5_000_000.0),
            decimal_places: Some(2),
            ..Default::default()
        });
        assert_eq!(
            plan_used_words(&status),
            "3% of the Claude plan's week used, extra usage $11,271.40 of $50,000.00"
        );
    }

    /// `/cost` on a plan shows what was billed, the API price, and the
    /// plan's windows, per token what was billed, and mixed each part.
    #[test]
    fn the_cost_shows_api_prices_and_plan_usage_where_a_plan_pays() {
        use crate::agents::{MAIN, WORKER};
        // Claude Code, main agent and workers.
        let cc = settings(model("cc:opus"), model("cc:opus"));
        let entries = vec![
            call(MAIN, 120_000, 8_000, 3.0, 0.0),
            call(WORKER, 30_000, 2_000, 0.4, 0.0),
        ];
        assert_eq!(
            report(&cc, entries.clone()),
            [
                (
                    false,
                    "$0.00 billed in this session · 150k input and 10k output tokens".to_string()
                ),
                (
                    false,
                    "  ≈ $3.40 at API prices, which the Claude plan covers".to_string()
                ),
                (
                    true,
                    "    the workers' share ≈ $0.40 at API prices · 30k input and 2k output tokens"
                        .to_string()
                ),
                (
                    false,
                    "  12% of the Claude plan's 5 hours used and 3% of its week used".to_string()
                ),
            ]
        );
        assert!((api_price(&CostLedger { entries }).unwrap() - 3.4).abs() < 1e-9);

        // The ChatGPT login, with its plan.
        let sol = settings(model("sol"), model("sol"));
        let lines = report(&sol, vec![call(MAIN, 50_000, 1_000, 0.9, 0.0)]);
        assert_eq!(
            lines[1].1,
            "  ≈ $0.90 at API prices, which the ChatGPT plan covers"
        );
        assert_eq!(lines[2].1, "  40% of the ChatGPT plan's week used");

        // Per token, the cost, as before, and no API price line.
        let opus = settings(model("opus"), model("opus"));
        let entries = vec![
            call(MAIN, 120_000, 8_000, 1.0, 1.0),
            call(WORKER, 30_000, 2_000, 0.2, 0.2),
        ];
        assert_eq!(
            report(&opus, entries.clone()),
            [
                (
                    false,
                    "$1.20 billed in this session · 150k input and 10k output tokens".to_string()
                ),
                (
                    true,
                    "  the workers' share is $0.20 · 30k input and 2k output tokens".to_string()
                ),
            ]
        );
        assert_eq!(
            api_price(&CostLedger { entries }),
            None,
            "nothing on a plan"
        );

        // Mixed, with the main agent on the Claude plan and the workers per token.
        let mixed = settings(model("cc:opus"), model("gemini"));
        assert_eq!(
            report(
                &mixed,
                vec![
                    call(MAIN, 120_000, 8_000, 3.0, 0.0),
                    call(WORKER, 30_000, 2_000, 0.5, 0.5),
                ]
            ),
            [
                (false, "$0.50 billed in this session · 150k input and 10k output tokens".to_string()),
                (true, "  main agent ≈ $3.00 at API prices, on the Claude plan · 120k input and 8k output tokens".to_string()),
                (true, "  workers $0.50, billed per token · 30k input and 2k output tokens".to_string()),
                (false, "  12% of the Claude plan's 5 hours used and 3% of its week used".to_string()),
            ]
        );
        // Nothing yet.
        assert_eq!(
            report(&cc, Vec::new()),
            [(
                false,
                "$0.00 billed in this session · 0 input and 0 output tokens".to_string()
            )]
        );
    }

    /// A main agent whose conversations ran on models paid for in different
    /// ways has a part for each, by each run's own model. The Claude plan's
    /// part stays the Claude plan's after a switch to the ChatGPT login,
    /// and a part billed per token says so.
    #[test]
    fn the_main_agents_part_is_split_by_the_plan_of_each_runs_model() {
        use crate::agents::{MAIN, WORKER};
        let run = |name: &str, entry: &arko_workflows::budget::CostEntry| RunCost {
            model: resolve_model(name).unwrap(),
            usage: match &entry.source {
                CostSource::Agent { usage, .. } => (**usage).clone(),
                CostSource::Manual { .. } => unreachable!(),
            },
        };
        let on_claude = call(MAIN, 120_000, 8_000, 3.0, 0.0);
        let on_chatgpt = call(MAIN, 50_000, 1_000, 0.9, 0.0);
        let worker = call(WORKER, 30_000, 2_000, 0.4, 0.0);
        // The session's main model is sol now, on the ChatGPT login.
        let switched = settings(model("sol"), model("cc:opus"));
        let runs = [run("cc:opus", &on_claude), run("sol", &on_chatgpt)];
        assert_eq!(
            report_with_runs(
                &switched,
                vec![on_claude.clone(), on_chatgpt.clone(), worker.clone()],
                &runs
            ),
            [
                (false, "$0.00 billed in this session · 200k input and 11k output tokens".to_string()),
                (true, "  main agent ≈ $3.00 at API prices, on the Claude plan · 120k input and 8k output tokens".to_string()),
                (true, "  main agent ≈ $0.90 at API prices, on the ChatGPT plan · 50k input and 1k output tokens".to_string()),
                (true, "  workers ≈ $0.40 at API prices, on the Claude plan · 30k input and 2k output tokens".to_string()),
                (false, "  12% of the Claude plan's 5 hours used and 3% of its week used".to_string()),
                (false, "  40% of the ChatGPT plan's week used".to_string()),
            ]
        );
        // Without the runs, the session's main model named the plan.
        assert!(
            report(&switched, vec![on_claude.clone(), on_chatgpt.clone()])
                .iter()
                .any(|(_, line)| line == "  ≈ $3.90 at API prices, which the ChatGPT plan covers")
        );
        // Runs of one plan, one of them before a switch, read as one part.
        let ledger = |entries: &[&arko_workflows::budget::CostEntry]| CostLedger {
            entries: entries.iter().map(|entry| (*entry).clone()).collect(),
        };
        let both = [run("cc:opus", &on_claude), run("cc:fable", &on_claude)];
        let (parts, _) = cost_shares(
            &ledger(&[&on_claude, &on_claude]),
            &switched,
            &both,
            &[],
            None,
            None,
        );
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].plan, Some("Claude plan"));
        assert_eq!(parts[0].input, 240_000);
        // From the Claude plan to a model billed per token.
        let per_token = call(MAIN, 10_000, 1_000, 0.2, 0.2);
        let runs = [run("cc:opus", &on_claude), run("opus", &per_token)];
        let opus = settings(model("opus"), model("opus"));
        let (parts, _) = cost_shares(
            &ledger(&[&on_claude, &per_token]),
            &opus,
            &runs,
            &[],
            None,
            None,
        );
        assert_eq!(
            parts.iter().map(|part| part.plan).collect::<Vec<_>>(),
            [Some("Claude plan"), None]
        );
        let total = CostShare::sum(&parts);
        assert!((total.billed - 0.2).abs() < 1e-9 && (total.api - 3.2).abs() < 1e-9);
        assert_eq!(total.plan, None);
    }

    #[test]
    fn worker_calls_in_progress_keep_their_billing_before_the_run_is_saved() {
        use crate::agents::WORKER;
        let session = settings(model("openai:sol"), model("openai:sol"));
        let ledger = CostLedger {
            entries: vec![
                call(WORKER, 120_000, 8_000, 3.0, 0.0),
                call(WORKER, 25_000, 1_000, 0.6, 0.6),
                call(WORKER, 50_000, 2_000, 0.9, 0.0),
            ],
        };
        for active in [Some(MULTIPLE_PLANS), None] {
            let (main, workers) = cost_shares(&ledger, &session, &[], &[], None, active);
            let lines = cost_lines(&main, &workers, &[]);
            assert!(lines.iter().any(|line| line.text
                == "workers ≈ $3.90 at API prices, on your plans · 170k input and 10k output tokens"));
        }
        let CostSource::Agent { usage, .. } = &ledger.entries[0].source else {
            unreachable!()
        };
        let runs = [RunCost {
            model: resolve_model("cc:opus").unwrap(),
            usage: (**usage).clone(),
        }];
        let (_, workers) = cost_shares(&ledger, &session, &[], &runs, None, Some("ChatGPT plan"));
        assert_eq!(workers.len(), 3);
        let shares: Vec<_> = workers
            .iter()
            .map(|share| (share.plan, share.input, share.billed))
            .collect();
        assert_eq!(
            shares,
            [
                (Some("Claude plan"), 120_000, 0.0),
                (Some("ChatGPT plan"), 50_000, 0.0),
                (None, 25_000, 0.6)
            ]
        );
    }

    /// The ledger says what the main agent used, calls under way included,
    /// and its runs only split it. What the runs haven't recorded yet (a
    /// turn under way) is the current conversation's, on its model's plan.
    #[test]
    fn calls_under_way_count_for_the_current_conversation() {
        use crate::agents::MAIN;
        let run = |name: &str, entry: &arko_workflows::budget::CostEntry| RunCost {
            model: resolve_model(name).unwrap(),
            usage: match &entry.source {
                CostSource::Agent { usage, .. } => (**usage).clone(),
                CostSource::Manual { .. } => unreachable!(),
            },
        };
        let on_claude = call(MAIN, 120_000, 8_000, 3.0, 0.0);
        let on_chatgpt = call(MAIN, 50_000, 1_000, 0.9, 0.0);
        let under_way = call(MAIN, 20_000, 500, 0.3, 0.0);
        let switched = settings(model("sol"), model("sol"));
        let ledger = CostLedger {
            entries: vec![on_claude.clone(), on_chatgpt.clone(), under_way],
        };
        let runs = [run("cc:opus", &on_claude), run("sol", &on_chatgpt)];
        let sol = resolve_model("sol").unwrap();
        let (parts, _) = cost_shares(&ledger, &switched, &runs, &[], Some(&sol), None);
        let shown: Vec<(Option<&str>, usize)> =
            parts.iter().map(|part| (part.plan, part.input)).collect();
        assert_eq!(
            shown,
            [
                (Some("Claude plan"), 120_000),
                (Some("ChatGPT plan"), 70_000)
            ]
        );
        assert!(
            (CostShare::sum(&parts).api - 4.2).abs() < 1e-9,
            "the ledger's total"
        );
        // Back in the Claude Code conversation, its turn under way is its.
        let opus = resolve_model("cc:opus").unwrap();
        let (parts, _) = cost_shares(&ledger, &switched, &runs, &[], Some(&opus), None);
        assert_eq!(parts[0].input, 140_000);
        assert_eq!(parts[1].input, 50_000);
    }

    /// A saved run's plan is its own model's and billing's, whatever the
    /// session reaches OpenAI models by now, and a run billed in different
    /// ways keeps the API price of what a plan paid for.
    #[test]
    fn a_saved_runs_plan_doesnt_follow_the_sessions_login_now() {
        use crate::agents::MAIN;
        let entry = call(MAIN, 50_000, 1_000, 0.9, 0.0);
        let usage = match &entry.source {
            CostSource::Agent { usage, .. } => (**usage).clone(),
            CostSource::Manual { .. } => unreachable!(),
        };
        let mut on_key = settings(model("sol"), model("sol"));
        on_key.openai_auth = Some(OpenAiAuth::ApiKey);
        let runs = [RunCost {
            model: resolve_model("sol").unwrap(),
            usage: usage.clone(),
        }];
        let ledger = CostLedger {
            entries: vec![entry.clone()],
        };
        let (parts, _) = cost_shares(&ledger, &on_key, &runs, &[], None, None);
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].plan, Some("ChatGPT plan"));
        assert!((parts[0].api - 0.9).abs() < 1e-9);
        // Some of a run's calls on the plan and some per token.
        let mixed = UsageInfo {
            billing: BillingKind::Mixed,
            total_cost: 3.0,
            billed_cost: Some(0.5),
            ..usage
        };
        assert!((at_api_prices(&mixed, mixed.billed()) - 3.0).abs() < 1e-9);
        let runs = [RunCost {
            model: resolve_model("cc:opus").unwrap(),
            usage: mixed,
        }];
        let (parts, _) = cost_shares(&CostLedger::default(), &on_key, &runs, &[], None, None);
        assert_eq!(parts[0].plan, Some("Claude plan"));
    }

    /// The picker offers only the efforts each model takes, and a model
    /// switched to without one gets the nearest to the effort before.
    #[test]
    fn each_model_takes_its_own_efforts() {
        use Effort::{High, Low, Max, Medium, Minimal, Xhigh};
        let efforts = |name: &str| efforts(&resolve_model(name).unwrap());
        assert_eq!(efforts("opus"), [Low, Medium, High, Xhigh, Max]);
        assert_eq!(efforts("cc:fable"), [Low, Medium, High, Xhigh, Max]);
        assert_eq!(efforts("sol"), [Low, Medium, High, Xhigh, Max]);
        assert_eq!(efforts("astra"), [Low, Medium, High, Xhigh, Max]);
        assert_eq!(efforts("gpt-6.2-astra"), [Low, Medium, High, Xhigh, Max]);
        assert_eq!(efforts("gpt-6.1-sol"), [Low, Medium, High, Xhigh, Max]);
        assert_eq!(efforts("terra"), [Low, Medium, High, Xhigh, Max]);
        assert_eq!(
            efforts("gpt-5.4-nano-2026-03-17"),
            [Low, Medium, High, Xhigh]
        );
        assert_eq!(efforts("gemini"), [Low, Medium, High]);
        assert_eq!(efforts("argon"), [Low, Medium, High]);
        assert_eq!(efforts("neon"), [Low, Medium, High, Xhigh]);
        assert_eq!(efforts("hydrogen"), [Low, Medium, High, Xhigh]);
        assert_eq!(efforts("helium"), [Minimal, Low, Medium, High, Xhigh]);
        assert_eq!(parse_effort("Minimal"), Ok(Minimal));
        assert_eq!(efforts("gemini-3.1-pro-preview"), [Low, Medium, High]);
        assert_eq!(efforts("gemini-3-pro-preview"), [Low, High]);
        assert!(efforts("gemini-2.0-flash").is_empty(), "it doesn't reason");
        assert_eq!(efforts("openrouter:x/y"), [Low, Medium, High, Xhigh, Max]);
        let fit = |name: &str, effort| fit_effort(&resolve_model(name).unwrap(), effort);
        assert_eq!(fit("gemini", Xhigh), High);
        assert_eq!(fit("neon", Max), Xhigh);
        assert_eq!(fit("hydrogen", Max), Xhigh);
        assert_eq!(fit("hydrogen", Minimal), Low);
        assert_eq!(fit("helium", Max), Xhigh);
        assert_eq!(fit("gemini-3-pro-preview", Medium), Low);
        assert_eq!(fit("opus", Medium), Medium);
        assert_eq!(
            efforts_text(&resolve_model("gemini").unwrap()),
            "low, medium or high"
        );
        assert_eq!(parse_effort("XHigh"), Ok(Xhigh));
        assert!(
            parse_effort("extreme")
                .unwrap_err()
                .contains("minimal, low, medium, high, xhigh, and max")
        );
    }

    #[test]
    fn antigravity_names_round_trip_without_changing_api_models() {
        for (name, alias) in AGY_MODELS {
            for input in [name.to_string(), alias.to_uppercase()] {
                let model = resolve_model(&input).unwrap();
                assert_eq!(model.provider, Provider::Antigravity);
                assert_eq!(model_name(&model), *name);
                assert_eq!(short_model_name(name), *alias);
                assert_eq!(plan_of(&model, None), Some("Google AI plan"));
            }
        }
        for alias in ["neon", "helium"] {
            let google = resolve_model(alias).unwrap();
            let agy = resolve_model(&format!("agy:{alias}")).unwrap();
            assert_eq!(
                serde_json::to_value(agy.pricing).unwrap(),
                serde_json::to_value(google.pricing).unwrap()
            );
            assert_eq!(agy.max_input_tokens, google.max_input_tokens);
            assert_eq!(agy.max_output_tokens, google.max_output_tokens);
        }
        assert_eq!(resolve_model("flash").unwrap().id, "gemini-4-hydrogen");
        assert_eq!(resolve_model("agy:flash").unwrap().id, "gemini-3.8-flash");
        assert!(resolve_model("agy:carbon").is_err());
        assert!(resolve_model("agy:").is_err());
        let menu = model_menu(|_| None, None, &[], &[]);
        let group = menu
            .iter()
            .find(|group| group.name == ANTIGRAVITY_GROUP)
            .unwrap();
        assert_eq!(
            group.models,
            AGY_MODELS
                .iter()
                .map(|(name, alias)| (name.to_string(), *alias))
                .collect::<Vec<_>>()
        );
    }

    /// The menu lists the ways that can be used first, says what the
    /// others need, and lists the agents' own models where it leaves them
    /// out.
    #[test]
    fn the_model_menu_puts_what_can_be_used_first() {
        let needs = |name: &str| {
            let on_key = name.starts_with("gpt-") || name.starts_with("openai:gpt-");
            (!on_key).then(|| format!("what {name} needs"))
        };
        let menu = model_menu(
            needs,
            Some(OpenAiAuth::ApiKey),
            &["gpt-5.6-terra", "gpt-6.2-sol"],
            &[],
        );
        assert_eq!(menu[0].name, "OpenAI · API");
        assert_eq!(menu[0].needs, None);
        let names: Vec<&str> = menu[0]
            .models
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(
            names,
            [
                "gpt-6.2-sol",
                "gpt-6.3-astra",
                "gpt-6.1-terra",
                "gpt-6-luna",
                "gpt-5.6-terra"
            ]
        );
        assert!(menu[1..].iter().all(|group| group.needs.is_some()));
        assert_eq!(menu[1].name, "Anthropic · Claude Plan");
        assert_eq!(
            menu[1].models[0],
            ("cc:claude-opus-5-5".to_string(), "cc:opus")
        );
        // Every model listed is one Arko knows.
        for group in &menu {
            for (name, _) in &group.models {
                assert!(resolve_model(name).is_ok(), "{name}");
            }
        }
    }

    /// OpenRouter serves any model, so its group lists the ones picked, newest
    /// first and eight at most, or one to start with while none were. The
    /// agents' models join it when they aren't among them.
    #[test]
    fn the_openrouter_group_lists_the_models_picked_or_one_to_start_with() {
        let group = |current: &[&str], recent: &[String]| {
            model_menu(|_| None, None, current, recent)
                .into_iter()
                .find(|group| group.name.starts_with("OpenRouter"))
                .unwrap()
                .models
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            group(&[], &[]),
            ["openrouter:anthropic/claude-opus-5.5"],
            "one to start with"
        );
        let picked: Vec<String> = (0..10).map(|n| format!("openrouter:acme/m{n}")).collect();
        let listed = group(&[], &picked);
        assert_eq!(listed.len(), 8);
        assert_eq!(listed[..2], ["openrouter:acme/m0", "openrouter:acme/m1"]);
        assert!(
            !listed.contains(&"openrouter:anthropic/claude-opus-5.5".to_string()),
            "{listed:?}"
        );
        // The current models that aren't picked come after.
        let listed = group(
            &["openrouter:acme/m1", "openrouter:other/now", "opus"],
            &picked[..2],
        );
        assert_eq!(
            listed,
            [
                "openrouter:acme/m0",
                "openrouter:acme/m1",
                "openrouter:other/now"
            ]
        );
        // Whether it can be used is still told by its sample model.
        let menu = model_menu(
            |name| (name == "openrouter:anthropic/claude-opus-5.5").then(|| "a key".to_string()),
            None,
            &[],
            &picked,
        );
        let openrouter = menu
            .iter()
            .find(|g| g.name.starts_with("OpenRouter"))
            .unwrap();
        assert_eq!(openrouter.needs.as_deref(), Some("a key"));
    }

    /// What the OpenRouter settings rule out is named when a model isn't on
    /// the list.
    #[test]
    fn a_model_the_settings_rule_out_is_said_to_be_ruled_out() {
        let catalog = catalog(CATALOG);
        let mut session = settings(model("openrouter:acme/typo"), model("opus"));
        let error = apply_catalog(
            &mut session,
            Ok(&catalog),
            false,
            Some("zero data retention, US only"),
        )
        .unwrap_err();
        assert!(
            error.contains("that your settings allow (zero data retention, US only)"),
            "{error}"
        );
        assert!(error.contains("/openrouter changes them"), "{error}");
        let error = apply_catalog(&mut session, Ok(&catalog), false, None).unwrap_err();
        assert!(
            error.contains("isn't in OpenRouter's model catalog of models that take tool calls"),
            "{error}"
        );
        assert!(!error.contains("settings"), "{error}");
    }

    /// Claude Code and the Anthropic API offer the same Claude models, Haiku
    /// 5.5 and Mythos 5.2 among them, and only Mythos comes with a note,
    /// since it needs access first.
    #[test]
    fn claude_code_and_the_api_offer_the_same_claude_models() {
        let menu = model_menu(|_| None, None, &[], &[]);
        let models = |provider: &str| {
            menu.iter()
                .find(|group| group.provider() == Some(provider))
                .unwrap()
                .models
                .clone()
        };
        let (cc, api) = (models("claude_code"), models("anthropic"));
        let on_cc: Vec<&str> = cc
            .iter()
            .map(|(name, _)| name.strip_prefix(CLAUDE_CODE).unwrap())
            .collect();
        let on_api: Vec<&str> = api.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(on_cc, on_api);
        assert!(cc.contains(&("cc:claude-haiku-5-5".to_string(), "cc:haiku")));
        assert!(cc.contains(&("cc:claude-mythos-5-2".to_string(), "cc:mythos")));
        assert!(api.contains(&("claude-haiku-5-5".to_string(), "haiku")));
        assert!(api.contains(&("claude-mythos-5-2".to_string(), "mythos")));
        for (name, alias) in cc.iter().chain(&api) {
            let note = model_note(name);
            assert_eq!(note, model_note(alias), "{alias}");
            assert_eq!(
                note.is_some(),
                name.ends_with("claude-mythos-5-2"),
                "{name}"
            );
        }
        assert_eq!(model_note("cc:mythos"), Some(MYTHOS_ACCESS));
        assert_eq!(model_note("claude-mythos-5-1"), Some(MYTHOS_ACCESS));
    }

    /// Claude Code's refusal of Claude Mythos says what access it needs.
    /// Other errors, also the same refusal of another model, stay as they
    /// are.
    #[test]
    fn a_refused_mythos_says_what_access_it_needs() {
        let refused = "There's an issue with the selected model (claude-mythos-5-1). It may not exist or you may not have access to it. Run /model to pick a different model.";
        let explained = explain_error(refused);
        assert!(explained.starts_with(refused), "{explained}");
        assert!(
            explained.ends_with(
                "Claude Mythos needs access through Anthropic's Cyber Verification Program."
            ),
            "{explained}"
        );
        for other in [
            "There's an issue with the selected model (claude-opus-5-5). It may not exist or you may not have access to it.",
            "Claude Code's request failed (server_error, status 500).",
            // A provider's words that quote Arko's own stay as they are.
            "OpenAI request failed (status 400): We could not save your note titled \u{201c}Invalid request: Daybreak isn't available for this model\u{201d}. Choose a shorter title.",
        ] {
            assert_eq!(explain_error(other), other);
        }
    }

    #[test]
    fn a_model_is_named_by_its_alias_when_it_has_one() {
        assert_eq!(short_model_name("gpt-6.2-sol"), "sol");
        assert_eq!(short_model_name("gpt-6.1-sol"), "gpt-6.1-sol");
        assert_eq!(short_model_name("gemini-4-carbon"), "carbon");
        assert_eq!(short_model_name("gemini-4-neon"), "neon");
        assert_eq!(short_model_name("gemini-4-hydrogen"), "hydrogen");
        assert_eq!(short_model_name("gemini-helium"), "helium");
        assert_eq!(short_model_name("claude-opus-5-5"), "opus");
        assert_eq!(short_model_name("cc:claude-haiku-5-5"), "cc:haiku");
        assert_eq!(
            short_model_name("gpt-5.4-nano-2026-03-17"),
            "gpt-5.4-nano-2026-03-17"
        );
        let long = "openrouter:some-maker/some-very-long-model-name-latest";
        let short = short_model_name(long);
        assert_eq!(short.chars().count(), 28);
        assert!(short.starts_with("openrouter:some-maker/") && short.ends_with('…'));
    }

    /// A note with no room for the aliases keeps what is wrong with the
    /// name and what it may have meant.
    #[test]
    fn an_unknown_model_error_is_cut_before_its_aliases() {
        let full = resolve_model("sool").unwrap_err();
        assert!(full.contains("an alias (opus = "), "{full}");
        assert_eq!(
            briefly(&full),
            "`sool` isn't a model Arko knows. Did you mean sol?"
        );
        assert_eq!(
            briefly(&resolve_model("gpt9").unwrap_err()),
            "`gpt9` isn't a model Arko knows."
        );
        // Other errors are short as they are.
        let openrouter = resolve_model("openrouter:").unwrap_err();
        assert_eq!(briefly(&openrouter), openrouter);
    }

    /// Every row pairs a registry model with a plain `org/name` slug, with no
    /// whitespace and no `:` suffix, and no slug is there twice. An ID is
    /// there twice only for its `-pro` slug, right after its own. Every
    /// aliased model has a row or is among those OpenRouter doesn't serve,
    /// and not both, so moving an alias fails here until the table follows.
    #[test]
    fn every_alias_has_one_decision_and_every_row_is_plain() {
        let mut ids = std::collections::HashSet::new();
        let mut slugs = std::collections::HashSet::new();
        let mut previous: Option<(&str, &str)> = None;
        for (id, slug) in OPENROUTER_EQUIVALENTS {
            let pro_of_previous = previous.is_some_and(|(before_id, before_slug)| {
                before_id == *id && *slug == format!("{before_slug}-pro")
            });
            assert!(ids.insert(*id) || pro_of_previous, "{id} has two rows");
            previous = Some((*id, *slug));
            assert!(Model::find(id).is_some(), "{id} isn't a registry model");
            let parts: Vec<&str> = slug.split('/').collect();
            assert_eq!(parts.len(), 2, "{slug}");
            assert!(parts.iter().all(|part| !part.is_empty()), "{slug}");
            assert!(
                !slug.contains(|c: char| c.is_whitespace() || ":@~".contains(c)),
                "{slug}"
            );
            assert!(slugs.insert(*slug), "{slug} has two rows");
        }
        for id in NOT_ON_OPENROUTER {
            assert!(Model::find(id).is_some(), "{id} isn't a registry model");
        }
        for (alias, id) in ALIASES {
            let tabled = ids.contains(id);
            let not_served = NOT_ON_OPENROUTER.contains(&id);
            assert!(
                tabled != not_served,
                "{alias} ({id}) needs a row or a place in NOT_ON_OPENROUTER, and not both"
            );
        }
    }

    /// A tabled slug, also with a routing suffix, is its model, and anything
    /// that only looks like one is none, meaning other versions and variants,
    /// suffixes other than the routing ones, other publishers, fine-tunes,
    /// and other cases.
    #[test]
    fn only_a_tabled_slug_is_its_model() {
        for (id, slug) in OPENROUTER_EQUIVALENTS {
            assert_eq!(openrouter_equivalent(slug), Some(*id), "{slug}");
            for suffix in OPENROUTER_ROUTING_SUFFIXES {
                assert_eq!(
                    openrouter_equivalent(&format!("{slug}{suffix}")),
                    Some(*id),
                    "{slug}{suffix}"
                );
            }
            let (org, name) = slug.split_once('/').unwrap();
            for lookalike in [
                format!("{slug}-v2"),
                format!("{slug}:batch"),
                format!("{slug}:free:floor"),
                format!("{slug}:FREE"),
                format!("{slug}-v2:floor"),
                format!("someorg/{name}"),
                format!("{slug}-ft-acme"),
                format!("~{slug}"),
                slug.to_uppercase(),
                format!("{org}/{name}x"),
                name.to_string(),
                id.to_string(),
            ] {
                assert_eq!(openrouter_equivalent(&lookalike), None, "{lookalike}");
            }
        }
    }

    /// Each slug in the table is one OpenRouter lists now. Run with the
    /// other live tests (`--ignored`). It reads OpenRouter's model list,
    /// which needs no key.
    #[tokio::test]
    #[ignore = "reads OpenRouter's model list"]
    async fn openrouter_still_lists_every_tabled_slug() {
        let body = arko_ai::http_client_builder()
            .timeout(std::time::Duration::from_secs(60))
            .build()
            .unwrap()
            .get("https://openrouter.ai/api/v1/models")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let listed: serde_json::Value = serde_json::from_str(&body).unwrap();
        let listed: std::collections::HashSet<&str> = listed["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|model| model["id"].as_str())
            .collect();
        let gone: Vec<&str> = OPENROUTER_EQUIVALENTS
            .iter()
            .map(|(_, slug)| *slug)
            .filter(|slug| !listed.contains(slug))
            .collect();
        assert!(gone.is_empty(), "OpenRouter no longer lists {gone:?}");
    }
}
