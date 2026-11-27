//! Whether each built-in skill loads automatically (its whole text in the
//! agents' instructions) or on demand (the agents see its description and load
//! it with `load_skill`), for every model and for particular models, kept in
//! `builtin-skills.json` in Arko's folder:
//!
//! ```json
//! {
//!   "prose": {
//!     "load": "on_demand",
//!     "models": { "claude-opus-5-5": "auto", "cc:claude-opus-5-5": "on_demand" }
//!   }
//! }
//! ```
//!
//! `load` is for every model the `models` don't name, and without it a skill
//! loads as the table in [`crate::builtin_skills`] says. A model pattern is a skill's
//! `models` pattern ([`arko_agents::skill::models_match`]): a model's ID or a
//! short name for it, `*` and `?` as wildcards, and `cc:` in front for the
//! model run through Claude Code (the Claude plan), so `opus` and `cc:opus`
//! tell the API and the plan apart. Where several patterns match a model, the
//! most specific wins ([`specificity`]).
//!
//! A session reads the file when it starts. A run keeps the choice it started
//! with (`SkillsConfig::embedded_auto_load` is saved with it), so a change
//! reaches new workers and new conversations, and the conversation going on
//! keeps its instructions and its prompt cache.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::builtin_skills::{Builtin, BuiltinSkills, find, names};

/// The file, in Arko's folder.
pub const FILE: &str = "builtin-skills.json";

/// How a built-in skill loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Load {
    /// Its whole text is in the instructions, which costs its tokens in
    /// every conversation and every worker.
    Auto,
    /// The agents see its description and load it when a task calls for it.
    OnDemand,
}

impl Load {
    /// Its name in the file and in `/builtin-skills`.
    #[allow(
        dead_code,
        reason = "the settings and /builtin-skills take it up with their drawings"
    )]
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::OnDemand => "on_demand",
        }
    }

    /// The load a word names, in the file's spelling or as typed
    /// (`on-demand`, `ondemand`).
    pub fn from_word(word: &str) -> Option<Self> {
        match word.trim().to_lowercase().replace(['-', ' '], "_").as_str() {
            "auto" | "auto_load" | "autoload" => Some(Self::Auto),
            "on_demand" | "ondemand" => Some(Self::OnDemand),
            _ => None,
        }
    }
}

/// One skill's choice.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillLoad {
    /// For every model `models` doesn't match. None is the skill's own
    /// default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load: Option<Load>,
    /// For the models each pattern matches.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, Load>,
}

impl SkillLoad {
    fn is_empty(&self) -> bool {
        self.load.is_none() && self.models.is_empty()
    }
}

/// The choices of `builtin-skills.json`, by skill name. A skill it doesn't
/// name loads as the table says.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct LoadSettings {
    pub skills: BTreeMap<String, SkillLoad>,
}

/// The settings with nothing chosen, for agents built before the session reads
/// the file, and for tests.
pub static NO_CHOICE: LoadSettings = LoadSettings {
    skills: BTreeMap::new(),
};

/// How specific a model pattern is, compared in order: a pattern with a
/// prefix such as `cc:` or `openrouter:` (it says how the model is reached)
/// beats one without, a pattern without wildcards beats one with, and then
/// the pattern with more characters that aren't wildcards wins. So for Opus on
/// the Claude plan, `cc:opus` beats `opus`, `claude-opus-5-5` beats
/// `claude-opus-*`, and `claude-opus-*` beats `claude-*`.
pub fn specificity(pattern: &str) -> (bool, bool, usize) {
    let pattern = pattern.trim();
    let prefixed = pattern
        .split_once(':')
        .is_some_and(|(prefix, _)| !prefix.is_empty() && !prefix.contains(['*', '?']));
    let wildcards = pattern.contains(['*', '?']);
    let literal = pattern.chars().filter(|c| !matches!(c, '*' | '?')).count();
    (prefixed, !wildcards, literal)
}

impl LoadSettings {
    /// How `skill` loads for an agent whose model goes by `model_names`
    /// ([`crate::skills::model_names`]). The most specific pattern that
    /// matches decides, and between two as specific that disagree, on demand
    /// wins, since it costs nothing until the skill is needed. With none, the
    /// skill's `load` decides, and then the table.
    pub fn load_of(&self, skill: &Builtin, model_names: &[String]) -> Load {
        let default = if skill.pre_loaded {
            Load::Auto
        } else {
            Load::OnDemand
        };
        let Some(choice) = self.skills.get(skill.name) else {
            return default;
        };
        choice
            .models
            .iter()
            .filter(|(pattern, _)| {
                !model_names.is_empty()
                    && arko_agents::skill::models_match(&[pattern.as_str()], model_names)
            })
            .max_by_key(|(pattern, load)| (specificity(pattern), **load == Load::OnDemand))
            .map(|(_, load)| *load)
            .or(choice.load)
            .unwrap_or(default)
    }

    /// The built-in skills `builtin` gives that load automatically for an
    /// agent whose model goes by `model_names`, in the table's order, for
    /// `SkillsConfig::embedded_auto_load`.
    pub fn auto_loaded(&self, builtin: &BuiltinSkills, model_names: &[String]) -> Vec<String> {
        builtin
            .given()
            .filter(|skill| self.load_of(skill, model_names) == Load::Auto)
            .map(|skill| skill.name.to_string())
            .collect()
    }

    /// The settings in `text`, a file's, with a warning for each part that
    /// is passed over: a name no built-in skill has, a load that isn't `auto`
    /// or `on_demand`, and a part of the wrong shape. The rest still counts,
    /// so one mistake doesn't undo every choice.
    pub fn parse(text: &str) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let mut settings = Self::default();
        let value: serde_json::Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(error) => {
                warnings.push(format!(
                    "{FILE} isn't valid JSON ({error}), so every built-in skill loads as it does by default"
                ));
                return (settings, warnings);
            }
        };
        let Some(skills) = value.as_object() else {
            warnings.push(format!(
                "{FILE} should hold an object of skill names, so every built-in skill loads as it does by default"
            ));
            return (settings, warnings);
        };
        let load_in = |value: &serde_json::Value, place: &str, warnings: &mut Vec<String>| {
            let load = value.as_str().and_then(Load::from_word);
            if load.is_none() {
                warnings.push(format!(
                    "{FILE} gives {place} the load {value}, which isn't auto or on_demand, so Arko skips it"
                ));
            }
            load
        };
        for (name, choice) in skills {
            if find(name).is_none() {
                warnings.push(format!(
                    "{FILE} names `{name}`, which isn't a built-in skill (they are {}), so Arko skips it",
                    crate::and_list(&names())
                ));
                continue;
            }
            let Some(choice) = choice.as_object() else {
                warnings.push(format!(
                    "{FILE} gives `{name}` {choice}, where an object with load and models goes, so Arko skips it"
                ));
                continue;
            };
            let mut skill = SkillLoad::default();
            for (key, value) in choice {
                match key.as_str() {
                    "load" => skill.load = load_in(value, &format!("`{name}`"), &mut warnings),
                    "models" => match value.as_object() {
                        Some(models) => {
                            for (pattern, load) in models {
                                let place = format!("`{name}` on `{pattern}`");
                                if pattern.trim().is_empty() {
                                    warnings.push(format!(
                                        "{FILE} has an empty model pattern for `{name}`, so Arko skips it"
                                    ));
                                } else if let Some(load) = load_in(load, &place, &mut warnings) {
                                    skill.models.insert(pattern.trim().to_string(), load);
                                }
                            }
                        }
                        None => warnings.push(format!(
                            "{FILE} gives `{name}` models of {value}, where an object of model patterns goes, so Arko skips them"
                        )),
                    },
                    other => warnings.push(format!(
                        "{FILE} gives `{name}` a `{other}`, which Arko doesn't know (it takes load and models), so Arko skips it"
                    )),
                }
            }
            if !skill.is_empty() {
                settings.skills.insert(name.clone(), skill);
            }
        }
        (settings, warnings)
    }

    /// The settings in `folder` (Arko's), with [`parse`](Self::parse)'s
    /// warnings. No file is no choice, without a warning.
    pub fn read(folder: &Path) -> (Self, Vec<String>) {
        let path = folder.join(FILE);
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Default::default(),
            Err(error) => (
                Self::default(),
                vec![format!(
                    "Arko couldn't read {} ({error}), so every built-in skill loads as it does by default",
                    path.display()
                )],
            ),
        }
    }

    /// Sets how `skill` loads, for every model (`pattern` none) or for the
    /// models `pattern` matches, and `None` clears that choice. A choice for
    /// every model that equals the table's default is kept, so it stays as
    /// chosen if a later version changes the default.
    #[allow(
        dead_code,
        reason = "the settings and /builtin-skills take it up with their drawings"
    )]
    pub fn set(&mut self, skill: &str, pattern: Option<&str>, load: Option<Load>) {
        let choice = self.skills.entry(skill.to_string()).or_default();
        match (pattern.map(str::trim), load) {
            (None, load) => choice.load = load,
            (Some(pattern), Some(load)) => {
                choice.models.insert(pattern.to_string(), load);
            }
            (Some(pattern), None) => {
                choice.models.remove(pattern);
            }
        }
        if choice.is_empty() {
            self.skills.remove(skill);
        }
    }

    /// Reads the file in `folder` again, makes `change` to what it holds, and
    /// writes it back (a temporary file renamed over it), so a change made by
    /// another session since this one read it is kept. It returns the
    /// settings written. Parts the read passed over are dropped from the file.
    #[allow(
        dead_code,
        reason = "the settings and /builtin-skills take it up with their drawings"
    )]
    pub fn update(folder: &Path, change: impl FnOnce(&mut Self)) -> Result<Self, String> {
        let (mut settings, _) = Self::read(folder);
        change(&mut settings);
        let mut bytes = serde_json::to_vec_pretty(&settings).map_err(|error| error.to_string())?;
        bytes.push(b'\n');
        std::fs::create_dir_all(folder)
            .map_err(|error| format!("could not create {} ({error})", folder.display()))?;
        let path = folder.join(FILE);
        let temporary = folder.join(format!(".{FILE}.{}.tmp", std::process::id()));
        std::fs::write(&temporary, &bytes)
            .map_err(|error| format!("could not write {} ({error})", temporary.display()))?;
        std::fs::rename(&temporary, &path).map_err(|error| {
            let _ = std::fs::remove_file(&temporary);
            format!("could not write {} ({error})", path.display())
        })?;
        Ok(settings)
    }
}

#[cfg(test)]
mod tests;
