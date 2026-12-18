//! The models a session can switch to, as the model picker offers them.
//! They are grouped by how they are reached, with what each group needs
//! that isn't there, for any front end (the full-screen view's picker, an
//! app's).

use crate::providers;
pub use crate::providers::ModelGroup;
use crate::remote::Models;

/// Returns the session default for plain OpenAI names.
pub(crate) fn openai_auth(models: &Models) -> Option<providers::OpenAiAuth> {
    match models.openai_auth.as_deref() {
        Some("OpenAI API key") => Some(providers::OpenAiAuth::ApiKey),
        Some(_) => Some(providers::OpenAiAuth::ChatGpt),
        None => None,
    }
}

/// The models by the way they are reached, as the picker lists them. In an
/// app that doesn't run `agy:` models ([`Models::antigravity`]) there is no
/// Antigravity group.
pub fn menu(models: &Models, needs: impl Fn(&str) -> Option<String>) -> Vec<providers::ModelGroup> {
    // (The conversation's may be none of the others, because one /resume went back
    // to.)
    let current = [
        models.main.as_str(),
        models.workers.as_str(),
        models.conversation.as_str(),
    ];
    in_app(
        providers::model_menu(needs, openai_auth(models), &current, &models.recent),
        models.antigravity,
    )
}

/// `menu` without the Antigravity group in an app that doesn't run `agy:`
/// models (`antigravity` false), since nothing the user does there makes them
/// usable.
fn in_app(mut menu: Vec<ModelGroup>, antigravity: bool) -> Vec<ModelGroup> {
    if !antigravity {
        menu.retain(|group| group.name != providers::ANTIGRAVITY_GROUP);
    }
    menu
}

/// Returns the billing label for `name` in the session's model picker.
/// `API, $5/$25` gives prices per million input and output tokens. `API`
/// alone means the price is unknown. Returns `None` for a model covered by
/// a plan or an unknown name.
pub fn billing(models: &Models, name: &str) -> Option<String> {
    crate::billing::label(name, openai_auth(models))
}

/// The models the picker lets you choose, as `/model` takes them, with
/// each one's alias, then its name. The input box completes these.
pub fn names(models: &Models, needs: impl Fn(&str) -> Option<String>) -> Vec<String> {
    menu(models, needs)
        .into_iter()
        .filter(|group| group.needs.is_none())
        .flat_map(|group| group.models)
        .flat_map(|(name, alias)| [alias.to_string(), name])
        .filter(|word| !word.is_empty())
        .collect()
}

/// The effort the model `name` (as `/model` takes it) last ran at in Arko's
/// folder `root`, when the model still takes it, as `/model` takes it too
/// (`high`). It is the effort of a session's main model or its workers',
/// and of a model switched to with `/model MODEL EFFORT`. A session that
/// starts without an effort doesn't use it. A picker can start on it.
pub fn last_effort(root: &std::path::Path, name: &str) -> Option<String> {
    providers::LastModels::effort_of(root, name).map(|effort| effort.to_string())
}

/// What the picker says beside the model `name` (as `/model` takes it),
/// when there is something to know before choosing it, such as the access
/// Claude Mythos needs.
pub fn note(name: &str) -> Option<&'static str> {
    providers::model_note(name)
}

/// What the model `name` needs that the session of `models` doesn't have.
/// That is Claude Code or Antigravity installed and signed in, a provider
/// the session's client reaches ([`Models::reachable`]), or for an `agy:`
/// model an app that runs them ([`Models::antigravity`]).
pub fn needs(models: &Models, name: &str) -> Option<String> {
    let model = providers::resolve_model(name).ok()?;
    match &model.provider {
        arko_ai::Provider::Antigravity if !models.antigravity => {
            Some(crate::antigravity::UNSUPPORTED_HOST.to_string())
        }
        arko_ai::Provider::ClaudeCode | arko_ai::Provider::Antigravity => {
            providers::missing_credential(name, None)
        }
        arko_ai::Provider::OpenAI => {
            let way = providers::way_of(&model, openai_auth(models));
            (!way.is_some_and(|way| models.reachable.iter().any(|key| key == way.key())))
                .then(|| providers::openai_credential(way).to_string())
        }
        provider
            if models
                .reachable
                .iter()
                .any(|key| key == providers::provider_key(provider)) =>
        {
            None
        }
        provider => Some(providers::credential_name(provider).to_string()),
    }
}

/// The models a new session can start on, before it opens. They are
/// grouped as the picker groups them, each group with what it needs that
/// isn't there, with the models a new session takes by default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSessionModels {
    pub groups: Vec<ModelGroup>,
    /// The default for OpenAI models named without a prefix.
    pub openai_auth: Option<crate::OpenAiAuth>,
    /// The main agent's model a new session takes by default (the last
    /// session's, else one the credentials allow), or `None` without any
    /// credential.
    pub main: Option<String>,
    /// The workers' model by default, when it isn't the main agent's.
    pub worker: Option<String>,
    /// Why the default isn't the last session's models as they were, when
    /// a credential one of them needs is gone.
    pub note: Option<String>,
}

/// The models a new session in Arko's folder `root` can start on, checked
/// as opening one checks them. That covers the keys (also those in the
/// `.env` files of `workspace`, the session's folder, else the current
/// directory), the ChatGPT login, Claude Code, and Antigravity. `antigravity`
/// says whether the app runs `agy:` models (it sets
/// [`Options::antigravity_helper`](crate::Options::antigravity_helper)).
/// Without it there is no Antigravity group, and no `agy:` model is a
/// default. It may run `claude auth status`, so call it off a UI thread.
pub fn for_new_session(
    root: &std::path::Path,
    workspace: Option<&std::path::Path>,
    antigravity: bool,
) -> NewSessionModels {
    let folder = workspace
        .map(std::path::Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok());
    let env = crate::credentials::Env::for_folder_in(folder.as_deref(), true, Some(root));
    crate::context::with_env(env, || models_for_new_session(root, antigravity))
}

fn models_for_new_session(root: &std::path::Path, antigravity: bool) -> NewSessionModels {
    let default = providers::default_models(None, root, antigravity);
    let auth = providers::choose_openai_auth(None, None)
        .ok()
        .map(|(auth, _)| auth);
    let current: Vec<&str> = default
        .iter()
        .flat_map(|default| std::iter::once(default.main.as_str()).chain(default.worker.as_deref()))
        .collect();
    let groups = providers::model_menu(
        |name| providers::missing_in_app(name, None, antigravity),
        auth,
        &current,
        &crate::openrouter::Settings::load(root).recent_names(),
    );
    NewSessionModels {
        groups: in_app(groups, antigravity),
        openai_auth: auth,
        main: default.as_ref().map(|default| default.main.clone()),
        worker: default.as_ref().and_then(|default| default.worker.clone()),
        note: default.and_then(|default| default.reason),
    }
}

/// Why an image of type `mime` can't go to the model `model` (an ID or
/// alias as `/model` takes it, as a session's status names its model) with
/// a message, or `None` when it can. The model may take no images, or not
/// this type. It checks nothing else, so it is cheap, and a front end asks
/// before it sends.
pub fn image_refusal(model: &str, mime: &str) -> Option<String> {
    let model = providers::resolve_model(model).ok()?;
    model.image_refusal(&arko_ai::Image::Base64 {
        data: "".into(),
        mime_type: mime.to_string(),
    })
}

/// Returns whether [`Options::cache_1h`](crate::Options::cache_1h) applies
/// to `model` with the selected `openai_auth`. Claude supports a 1-hour
/// cache on an API key, on OpenRouter, and in Claude Code. Otherwise Claude
/// Code chooses the duration itself (1 hour on a Claude plan). OpenAI
/// GPT-5.6 and later support a 12-hour cache on an API key. Other models
/// have no selectable duration.
pub fn takes_long_cache(model: &str, openai_auth: Option<crate::OpenAiAuth>) -> bool {
    providers::resolve_model(model)
        .is_ok_and(|model| providers::takes_long_cache(&model, openai_auth))
}

/// Whether the model `model` takes Claude's 1-hour prompt cache, which is
/// [`takes_long_cache`] without an OpenAI API key.
pub fn takes_cache_1h(model: &str) -> bool {
    takes_long_cache(model, None)
}

/// A model's name as people say it ("Opus 5.5", "GPT-6.1 Sol", "Gemini
/// 3.1 Pro Preview"), from an ID or alias as `/model` takes it. `cc:` and
/// `openrouter:` say how a model is reached rather than which it is, so
/// they are left out, as is an OpenRouter slug's maker.
pub fn display_name(model: &str) -> String {
    let id =
        providers::resolve_model(model).map_or_else(|_| model.trim().to_string(), |model| model.id);
    let id = id.rsplit('/').next().unwrap_or(&id);
    let mut words: Vec<&str> = id.split('-').filter(|word| !word.is_empty()).collect();
    // A date at the end (claude-sonnet-4-5-20250929) isn't part of the name.
    if words
        .last()
        .is_some_and(|last| last.len() == 8 && last.chars().all(|c| c.is_ascii_digit()))
    {
        words.pop();
    }
    let capital = |word: &&str| -> String {
        let mut chars = word.chars();
        chars
            .next()
            .map(|first| first.to_uppercase().chain(chars).collect())
            .unwrap_or_default()
    };
    match words.as_slice() {
        // claude-opus-5-5 → Opus 5.5
        ["claude", family, version @ ..] if !version.is_empty() => {
            format!("{} {}", capital(family), version.join("."))
        }
        // gpt-6.1-sol → GPT-6.1 Sol
        ["gpt", version, rest @ ..] => std::iter::once(format!("GPT-{version}"))
            .chain(rest.iter().map(capital))
            .collect::<Vec<_>>()
            .join(" "),
        words => words.iter().map(capital).collect::<Vec<_>>().join(" "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The 1-hour cache applies to Claude models on an API key, on OpenRouter
    /// or in Claude Code, and to no other. The long cache also applies to
    /// OpenAI models that have one, on an API key.
    #[test]
    fn the_1_hour_cache_applies_to_claude_by_api_key_openrouter_or_claude_code() {
        assert!(takes_long_cache("sol", Some(crate::OpenAiAuth::ApiKey)));
        assert!(!takes_long_cache("sol", Some(crate::OpenAiAuth::ChatGpt)));
        for model in [
            "opus",
            "sonnet",
            "claude-opus-5-5",
            "openrouter:anthropic/claude-opus-5.5",
            "cc:opus",
        ] {
            assert!(takes_cache_1h(model), "{model}");
        }
        for model in [
            "sol",
            "gemini",
            "openrouter:meta/small-model",
            "no such model",
        ] {
            assert!(!takes_cache_1h(model), "{model}");
        }
    }

    /// Models go by the names people say, also by their aliases and on any
    /// way to reach them.
    #[test]
    fn models_have_names_people_say() {
        assert_eq!(display_name("claude-opus-5-5"), "Opus 5.5");
        assert_eq!(display_name("gpt-6.1-sol"), "GPT-6.1 Sol");
        assert_eq!(
            display_name("gemini-3.1-pro-preview"),
            "Gemini 3.1 Pro Preview"
        );
        assert_eq!(display_name("claude-sonnet-4-5-20250929"), "Sonnet 4.5");
        assert_eq!(
            display_name("openrouter:meta-llama/llama-4-maverick"),
            "Llama 4 Maverick"
        );
        assert_eq!(
            display_name("openrouter:anthropic/claude-opus-5.5"),
            "Opus 5.5"
        );
        assert_eq!(display_name("luna"), "GPT-6 Luna");
        assert_eq!(display_name("terra"), "GPT-6.1 Terra");
        assert_eq!(display_name("sol"), "GPT-6.2 Sol");
        assert_eq!(display_name("astra"), "GPT-6.3 Astra");
        assert_eq!(display_name("gemini"), "Gemini 4 Carbon");
        assert_eq!(display_name("argon"), "Gemini 4 Argon");
        assert_eq!(display_name("neon"), "Gemini 4 Neon");
        assert_eq!(display_name("flash"), "Gemini 4 Hydrogen");
        assert_eq!(display_name("helium"), "Gemini Helium");
        assert_eq!(display_name("agy:helium"), "Gemini Helium");
        assert_eq!(display_name("cc:opus"), "Opus 5.5");
    }

    /// A front end learns before it sends which images a model can't take.
    #[test]
    fn images_a_model_cant_take_are_known_before_they_are_sent() {
        assert_eq!(image_refusal("luna", "image/png"), None);
        assert_eq!(image_refusal("opus", "image/jpeg"), None);
        let gif = image_refusal("gemini", "image/gif").expect("Gemini takes no GIF");
        assert!(gif.to_lowercase().contains("gif"), "{gif}");
        assert_eq!(image_refusal("no such model", "image/png"), None);
    }

    /// A new session's OpenRouter models are the ones picked in Arko's
    /// folder, and an open session's are those it publishes.
    #[test]
    fn the_openrouter_models_picked_are_listed_for_new_and_open_sessions() {
        let root = tempfile::tempdir().unwrap();
        let openrouter = |groups: Vec<ModelGroup>| {
            groups
                .into_iter()
                .find(|group| group.name.starts_with("OpenRouter"))
                .unwrap()
                .models
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
        };
        let before = for_new_session(root.path(), Some(root.path()), false);
        assert_eq!(
            openrouter(before.groups),
            ["openrouter:anthropic/claude-opus-5.5"]
        );
        crate::openrouter::remember(root.path(), "openrouter:acme/one");
        crate::openrouter::remember(root.path(), "openrouter:acme/two");
        let after = for_new_session(root.path(), Some(root.path()), false);
        assert_eq!(
            openrouter(after.groups),
            ["openrouter:acme/two", "openrouter:acme/one"]
        );
        let open = Models {
            recent: vec!["openrouter:acme/three".into()],
            ..Models::default()
        };
        assert_eq!(openrouter(menu(&open, |_| None)), ["openrouter:acme/three"]);
        assert!(names(&open, |_| None).contains(&"openrouter:acme/three".to_string()));
        // The model of the conversation the session went back to is listed,
        // also when it is none of the others.
        let resumed = Models {
            conversation: "openrouter:acme/four".into(),
            ..open
        };
        assert!(openrouter(menu(&resumed, |_| None)).contains(&"openrouter:acme/four".to_string()));
    }

    /// An app that doesn't run `agy:` models is offered none, before a session
    /// opens and in one, and is told why one can't be used. An app that runs
    /// them has the group.
    #[test]
    fn an_app_without_antigravity_is_offered_no_agy_models() {
        let has_group = |groups: &[ModelGroup]| {
            groups
                .iter()
                .any(|group| group.name == providers::ANTIGRAVITY_GROUP)
        };
        let cant = Some(crate::antigravity::UNSUPPORTED_HOST);
        let models = Models {
            reachable: vec!["openai".into()],
            openai_auth: Some("OpenAI API key".into()),
            ..Models::default()
        };
        assert!(!has_group(&menu(&models, |name| needs(&models, name))));
        assert_eq!(needs(&models, "agy:neon").as_deref(), cant);
        assert!(!names(&models, |name| needs(&models, name)).contains(&"agy:neon".to_string()));
        assert_eq!(needs(&models, "luna"), None);
        let runs_agy = Models {
            antigravity: true,
            ..models.clone()
        };
        assert!(has_group(&menu(&runs_agy, |name| needs(&runs_agy, name))));
        assert_ne!(needs(&runs_agy, "agy:neon").as_deref(), cant);
        let root = tempfile::tempdir().unwrap();
        let before = |antigravity| for_new_session(root.path(), Some(root.path()), antigravity);
        assert!(!has_group(&before(false).groups));
        assert!(has_group(&before(true).groups));
    }

    #[test]
    fn openai_groups_offer_each_route_with_its_own_price_and_credential() {
        use providers::OpenAiAuth::{ApiKey, ChatGpt};
        for (default, other) in [(ChatGpt, ApiKey), (ApiKey, ChatGpt)] {
            let mut models = Models {
                openai_auth: Some(default.describe().into()),
                reachable: vec![default.key().into(), other.key().into()],
                main: format!("{}gpt-6-luna", default.prefix()),
                workers: format!("{}gpt-5.6-terra", other.prefix()),
                ..Models::default()
            };
            let groups = menu(&models, |name| needs(&models, name));
            let openai: Vec<_> = groups
                .iter()
                .filter(|g| g.name.starts_with("OpenAI,"))
                .collect();
            assert_eq!(openai.len(), 2);
            assert!(openai.iter().all(|group| group.needs.is_none()));
            assert_eq!(openai[0].models[0].1, "sol");
            assert_eq!(openai[1].models[0].1, format!("{}sol", other.prefix()));
            assert!(openai[0].models.iter().any(|(id, _)| id == &models.main));
            assert_eq!(openai[0].models.len(), 4);
            assert!(openai[1].models.iter().any(|(id, _)| id == &models.workers));
            assert!(
                billing(&models, "openai:sol")
                    .unwrap()
                    .starts_with("API, $")
            );
            assert_eq!(billing(&models, "chatgpt:sol"), None);
            assert_eq!(billing(&models, "sol").is_some(), default == ApiKey);
            models.reachable.remove(0);
            assert_eq!(
                needs(&models, "sol").as_deref(),
                Some(providers::openai_credential(Some(default)))
            );
            let offered = names(&models, |name| needs(&models, name));
            assert!(!offered.contains(&"sol".to_string()));
            assert!(offered.contains(&format!("{}sol", other.prefix())));
        }
    }

    /// A new session's models come grouped, before any session opens.
    #[test]
    fn a_new_sessions_models_are_listed_before_it_opens() {
        let root = tempfile::tempdir().unwrap();
        let models = for_new_session(root.path(), Some(root.path()), false);
        assert!(!models.groups.is_empty());
        assert!(models.groups.iter().all(|group| !group.models.is_empty()));
        // The thread is back in its own context, outside any session.
        assert!(crate::context::env().is_none());
    }
}
