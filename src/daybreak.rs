//! Daybreak on the ChatGPT login. The default and each OpenAI model's
//! own setting are kept in `daybreak.json` in Arko's folder. A session
//! reads the file as it opens. A change applies to that session at once.

use std::collections::BTreeMap;
use std::path::Path;

use arko_ai::{Daybreak, Provider};

use crate::providers;

const FILE: &str = "daybreak.json";
const USAGE: &str = "Use /daybreak on|off or /daybreak MODEL on|off|default.";

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Saved {
    /// The default, the only setting in older files.
    pub on: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, bool>,
}

/// The settings for a new session. Off without the file or when it can't
/// be read.
pub fn read(root: &Path) -> Saved {
    load(root).unwrap_or_default()
}

fn load(root: &Path) -> Result<Saved, String> {
    let file = root.join(FILE);
    let result = match std::fs::read(&file) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(std::io::Error::from),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Saved::default()),
        Err(error) => Err(error),
    };
    result.map_err(|error| format!("Couldn't read {} ({error})", file.display()))
}

fn state(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn default_line(on: bool) -> String {
    format!("Daybreak is {} by default.", state(on))
}

/// What `/daybreak` says about this session and its current login.
pub async fn describe(client: &arko_ai::LLMClient) -> String {
    let settings = client.daybreak();
    let mut lines = vec![default_line(settings.enabled())];
    for (id, on) in settings.model_settings() {
        lines.push(format!("{id}: {}", state(on)));
    }
    lines.push(if client.has_openai_route(arko_ai::OpenAIRoute::ChatGpt) {
        match client.daybreak_models().await {
            Some(models) if models.is_empty() => "This login offers Daybreak on no models.".into(),
            Some(models) => format!("Offered on this login: {}", models.join(", ")),
            None => "Couldn't check which models offer Daybreak.".into(),
        }
    } else {
        "This session doesn't use a ChatGPT login.".into()
    });
    lines.join("\n")
}

enum Change {
    Default(bool),
    Model(String, Option<bool>),
}

impl Change {
    fn parse(argument: &str) -> Result<Self, String> {
        let mut words = argument.split_whitespace();
        let first = words.next().ok_or(USAGE)?;
        let on_off = |value: &str| match value.to_ascii_lowercase().as_str() {
            "on" => Ok(true),
            "off" => Ok(false),
            _ => Err(USAGE.to_string()),
        };
        let Some(value) = words.next() else {
            return on_off(first).map(Self::Default);
        };
        if words.next().is_some() {
            return Err(USAGE.into());
        }
        let on = if value.eq_ignore_ascii_case("default") {
            None
        } else {
            Some(on_off(value)?)
        };
        let name = first;
        let model = providers::resolve_model(name)
            .map_err(|error| providers::briefly(&error).to_string())?;
        if model.provider != Provider::OpenAI {
            return Err(format!(
                "{name} isn't an OpenAI model. Daybreak is for OpenAI models on the ChatGPT login."
            ));
        }
        Ok(Self::Model(model.id, on))
    }

    /// Change one entry in the file, keeping changes from other sessions.
    fn save(&self, root: &Path) -> Result<(), String> {
        let _lock = crate::session::lock_setting(root, FILE)?;
        let mut saved = load(root)?;
        match self {
            Self::Default(on) => saved.on = *on,
            Self::Model(id, Some(on)) => {
                saved.models.insert(id.clone(), *on);
            }
            Self::Model(id, None) => {
                saved.models.remove(id);
            }
        }
        let file = root.join(FILE);
        let text = serde_json::to_string_pretty(&saved).map_err(|error| error.to_string())?;
        crate::session::write_whole(&file, (text + "\n").as_bytes())
            .map_err(|error| format!("Couldn't write {} ({error})", file.display()))
    }
}

/// Change the running session only once the file is saved.
pub fn change(root: &Path, settings: &Daybreak, argument: &str) -> Result<String, String> {
    let change = Change::parse(argument)?;
    crate::blocking(|| change.save(root))?;
    Ok(match change {
        Change::Default(on) => {
            settings.set_enabled(on);
            default_line(on)
        }
        Change::Model(id, on) => {
            settings.set_for_model(&id, on);
            match on {
                Some(on) => format!("Daybreak is {} for {id}.", state(on)),
                None => format!(
                    "{id} uses the default for Daybreak ({}).",
                    state(settings.enabled())
                ),
            }
        }
    })
}

/// What a session says once of a model a request went without Daybreak for,
/// as its catalog didn't confirm it offers Daybreak.
pub fn unconfirmed(model: &str) -> String {
    format!("Daybreak couldn't be confirmed for {model}, so its requests go without it.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_setting_becomes_the_default_and_model_settings_survive_a_change_to_it() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        assert!(!read(root).on);
        std::fs::write(root.join(FILE), r#"{"on":true}"#).unwrap();
        let first = Daybreak::new(read(root).on);
        let other = Daybreak::new(read(root).on);
        assert!(first.enabled());
        assert_eq!(
            change(root, &first, "Astra OFF").unwrap(),
            "Daybreak is off for gpt-6.3-astra."
        );
        assert!(read(root).on);
        assert!(!first.enabled_for("gpt-6.3-astra"));
        assert!(first.enabled_for("gpt-6.2-astra"));
        change(root, &other, "sol on").unwrap();
        change(root, &first, "off").unwrap();
        assert!(!first.enabled_for("gpt-6.2-sol"));
        let saved = read(root);
        assert!(!saved.on);
        assert_eq!(
            saved.models,
            BTreeMap::from([
                ("gpt-6.3-astra".into(), false),
                ("gpt-6.2-sol".into(), true)
            ])
        );
        change(root, &other, "gpt-6.2-sol default").unwrap();
        assert_eq!(read(root).models, first.model_settings());
        assert!(other.enabled_for("gpt-6.2-sol"));
    }

    #[test]
    fn an_invalid_command_or_failed_save_leaves_both_settings_alone() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let settings = Daybreak::new(false);
        for bad in [
            "default",
            "luna",
            "luna yes",
            "luna on now",
            "opus on",
            "openrouter:openai/gpt-6-sol on",
            "typo on",
        ] {
            assert!(change(root, &settings, bad).is_err(), "{bad}");
        }
        assert!(!root.join(FILE).exists());
        let held = crate::session::lock_setting(root, FILE).unwrap();
        assert!(change(root, &settings, "on").is_err());
        drop(held);
        std::fs::write(root.join(FILE), "not json").unwrap();
        assert!(!read(root).on);
        assert!(change(root, &settings, "luna on").is_err());
        assert_eq!(
            std::fs::read_to_string(root.join(FILE)).unwrap(),
            "not json"
        );
        assert!(!settings.enabled());
        assert!(settings.model_settings().is_empty());
    }
}
