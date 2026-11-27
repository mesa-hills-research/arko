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
//! loads as the table in [`crate::builtin_skills`] says. A model pattern names
//! a model as Arko does, by its ID or a short name for it (`claude-opus-5-5`,
//! `opus`), with `*` and `?` as wildcards, and names one way of reaching it:
//! without a prefix by API key, with `cc:` in Claude Code on the Claude plan,
//! with `agy:` in Antigravity, and with `openrouter:` on OpenRouter. So `opus`
//! is Opus by API key and `cc:opus` Opus on the plan, and a choice for both
//! takes both. Where several patterns match, the most specific wins
//! ([`specificity`]).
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

/// The ways of reaching a model that a pattern or a model name can start
/// with, `claude-code:` read as `cc:`.
const ROUTES: [&str; 4] = ["cc:", "claude-code:", "agy:", "openrouter:"];

/// `text`'s way of reaching a model (its prefix, `cc:` for `claude-code:`, or
/// none for the API) and the rest.
fn route(text: &str) -> (&'static str, &str) {
    let text = text.trim();
    for prefix in ROUTES {
        // (`get` is None where the prefix's length falls inside a character.)
        if text
            .get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        {
            let route = if prefix == "claude-code:" {
                "cc:"
            } else {
                prefix
            };
            return (route, &text[prefix.len()..]);
        }
    }
    ("", text)
}

/// `pattern` as the file keeps it: its way of reaching a model in one
/// spelling (`cc:` for `claude-code:`) and in lower case, as matching reads it,
/// so two spellings of one pattern are one entry.
/// A pattern without wildcards that names a model Arko knows is kept as Arko
/// names that model (`cc:opus` as `cc:claude-opus-5-5`), so its alias and its
/// ID are one entry, whether the file or a command gives it.
pub fn canonical(pattern: &str) -> String {
    let (way, rest) = route(pattern);
    let written = format!("{way}{}", rest.trim().to_lowercase());
    if rest.contains(['*', '?']) {
        return written;
    }
    crate::providers::resolve_model(&written)
        .map(|model| crate::providers::model_name(&model).to_lowercase())
        .ok()
        .filter(|named| route(named).0 == way)
        .unwrap_or(written)
}

/// Whether `pattern` matches a model that goes by `model_names`
/// ([`crate::skills::model_names`]): both name the same way of reaching it,
/// and the rest of the pattern matches the rest of one of the model's names
/// on that way, as a skill's `models` pattern does
/// ([`arko_agents::skill::models_match`]). A model reached another way than by
/// API key also goes by its plain names, which only patterns for the API
/// would match, so those are left out.
fn pattern_matches(pattern: &str, model_names: &[String]) -> bool {
    let routed = model_names
        .iter()
        .map(|name| route(name).0)
        .find(|route| !route.is_empty())
        .unwrap_or("");
    let (wanted, rest) = route(pattern);
    if wanted != routed || rest.is_empty() {
        return false;
    }
    let names: Vec<&str> = model_names
        .iter()
        .map(|name| route(name))
        .filter(|(route, _)| *route == routed)
        .map(|(_, rest)| rest)
        .collect();
    arko_agents::skill::models_match(&[rest], &names)
}

/// How specific a model pattern is, compared in order: a pattern without
/// wildcards beats one with, and then the pattern with more characters that
/// aren't wildcards wins. So `claude-opus-5-5` beats `claude-opus-*`, and
/// `claude-opus-*` beats `claude-*`. (Two patterns for different ways of
/// reaching a model never both match it.)
pub fn specificity(pattern: &str) -> (bool, usize) {
    let (_, rest) = route(pattern);
    let wildcards = rest.contains(['*', '?']);
    let literal = rest.chars().filter(|c| !matches!(c, '*' | '?')).count();
    (!wildcards, literal)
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
            .filter(|(pattern, _)| pattern_matches(pattern, model_names))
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
                                let (_, rest) = route(pattern);
                                if rest.trim().is_empty() {
                                    warnings.push(format!(
                                        "{FILE} has an empty model pattern for `{name}`, so Arko skips it"
                                    ));
                                } else if pattern.trim().contains(char::is_whitespace) {
                                    // A command couldn't name it to change it.
                                    warnings.push(format!(
                                        "{FILE} has the model pattern `{pattern}` for `{name}`, with a space in it, which no model name has, so Arko skips it"
                                    ));
                                } else if let Some(load) = load_in(load, &place, &mut warnings) {
                                    // Two spellings of one pattern that disagree give
                                    // on demand, as two patterns as specific do.
                                    skill
                                        .models
                                        .entry(canonical(pattern))
                                        .and_modify(|kept| {
                                            if *kept != load {
                                                *kept = Load::OnDemand;
                                            }
                                        })
                                        .or_insert(load);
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

    /// Whether the file has a row for `pattern` (in any spelling) for
    /// `skill`.
    pub fn has_row(&self, skill: &str, pattern: &str) -> bool {
        self.skills
            .get(skill)
            .is_some_and(|choice| choice.models.contains_key(&canonical(pattern)))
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
        match (pattern.map(canonical), load) {
            (None, load) => choice.load = load,
            (Some(pattern), Some(load)) => {
                choice.models.insert(pattern, load);
            }
            (Some(pattern), None) => {
                choice.models.remove(&pattern);
            }
        }
        if choice.is_empty() {
            self.skills.remove(skill);
        }
    }

    /// Reads the file in `folder` again, makes `change` to what it holds, and
    /// writes it back whole, all under a lock on a file beside it, so a change
    /// another session makes meanwhile isn't lost. It returns the settings
    /// written. Parts the read passed over are dropped from the file. It
    /// blocks while another session holds the lock.
    #[allow(
        dead_code,
        reason = "the settings and /builtin-skills take it up with their drawings"
    )]
    pub fn update(folder: &Path, change: impl FnOnce(&mut Self)) -> Result<Self, String> {
        let _lock = lock(folder)?;
        let (mut settings, _) = Self::read(folder);
        let before = settings.clone();
        change(&mut settings);
        if settings == before && folder.join(FILE).exists() {
            return Ok(settings);
        }
        let path = folder.join(FILE);
        let text = serde_json::to_string_pretty(&settings).map_err(|error| error.to_string())?;
        crate::session::write_whole(&path, (text + "\n").as_bytes())
            .map_err(|error| format!("Couldn't write {} ({error})", path.display()))?;
        Ok(settings)
    }
}

/// The pattern `/builtin-skills` keeps for `word`, a model as the user
/// types it: a model Arko knows (`opus`, `cc:opus`) as Arko names it on its
/// way of reaching it (`claude-opus-5-5`, `cc:claude-opus-5-5`), or a pattern
/// with `*` or `?` as written.
pub fn pattern_for(word: &str) -> Result<String, String> {
    let (_, rest) = route(word);
    if rest.contains(['*', '?']) {
        return Ok(canonical(word));
    }
    crate::providers::resolve_model(word)
        .map(|_| canonical(word))
        .map_err(|_| {
            format!(
                "{word} isn't a model Arko knows. /model lists them, and a pattern with * names several."
            )
        })
}

/// A pattern as a reply says it: the model, then the way of reaching it
/// (`claude-opus-5-5 on the Claude plan`).
pub fn describe_pattern(pattern: &str) -> String {
    let (route, rest) = route(pattern);
    let way = match route {
        "cc:" => "on the Claude plan",
        "agy:" => "in Antigravity",
        "openrouter:" => "on OpenRouter",
        _ => "by API key",
    };
    format!("{rest} {way}")
}

/// A pattern's model (or pattern) without its way of reaching it, and that way
/// as the settings say it.
pub fn route_name(pattern: &str) -> (&str, &'static str) {
    let (route, rest) = route(pattern);
    let way = match route {
        "cc:" => "Claude plan",
        "agy:" => "Antigravity",
        "openrouter:" => "OpenRouter",
        _ => "API key",
    };
    (rest, way)
}

/// How a reply says a load: it loads `automatically` or `on demand`.
pub fn load_words(load: Load) -> &'static str {
    match load {
        Load::Auto => "automatically",
        Load::OnDemand => "on demand",
    }
}

impl LoadSettings {
    /// How the file has `skill` load on the models `pattern` names, or with
    /// none on every model without a row of its own (the table's default
    /// where it says nothing).
    pub fn load_on(&self, skill: &Builtin, pattern: Option<&str>) -> Load {
        let choice = self.skills.get(skill.name);
        let every = choice
            .and_then(|choice| choice.load)
            .unwrap_or(if skill.pre_loaded {
                Load::Auto
            } else {
                Load::OnDemand
            });
        match pattern {
            None => every,
            Some(pattern) => choice
                .and_then(|choice| choice.models.get(&canonical(pattern)).copied())
                .unwrap_or(every),
        }
    }

    /// Each built-in skill as the settings show it: whether `builtin` leaves
    /// it out by name, and how it loads, on models without a row and on each
    /// row's.
    pub fn settings_rows(
        &self,
        builtin: &BuiltinSkills,
    ) -> Vec<crate::remote::BuiltinSkillSetting> {
        crate::builtin_skills::BUILTIN
            .iter()
            .map(|skill| crate::remote::BuiltinSkillSetting {
                name: skill.name.to_string(),
                on: !builtin.off.iter().any(|off| off == skill.name),
                load: self.load_on(skill, None).name().to_string(),
                models: self
                    .skills
                    .get(skill.name)
                    .map(|choice| {
                        choice
                            .models
                            .iter()
                            .map(|(pattern, load)| {
                                let (model, route) = route_name(pattern);
                                crate::remote::ModelLoadSetting {
                                    pattern: pattern.clone(),
                                    model: model.to_string(),
                                    route: route.to_string(),
                                    load: load.name().to_string(),
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            })
            .collect()
    }

    /// How the built-in skills `builtin` gives load, as `/builtin-skills`
    /// says it: those with no rows for models together, by their load on
    /// every model, then each with rows, every row as the file has it (a row
    /// can be an exception to a pattern's row, so none is left out).
    pub fn describe(&self, builtin: &BuiltinSkills) -> String {
        let mut simple: Vec<(Load, Vec<&str>)> = Vec::new();
        let mut with_rows: Vec<String> = Vec::new();
        for skill in builtin.given() {
            let every = self.load_on(skill, None);
            let rows: Vec<String> = self
                .skills
                .get(skill.name)
                .map(|choice| {
                    choice
                        .models
                        .iter()
                        .map(|(pattern, load)| {
                            format!("{} on {}", load_words(*load), describe_pattern(pattern))
                        })
                        .collect()
                })
                .unwrap_or_default();
            if rows.is_empty() {
                match simple.iter_mut().find(|(load, _)| *load == every) {
                    Some((_, names)) => names.push(skill.name),
                    None => simple.push((every, vec![skill.name])),
                }
            } else {
                with_rows.push(format!(
                    "{} loads {} on models without a row, {}.",
                    skill.name,
                    load_words(every),
                    crate::and_list(&rows)
                ));
            }
        }
        let all = builtin.given().count();
        let mut sentences: Vec<String> = simple
            .into_iter()
            .map(|(load, names)| {
                if names.len() == all && all > 1 {
                    format!("They load {} on every model.", load_words(load))
                } else {
                    format!(
                        "{} {} {}.",
                        crate::and_list(&names),
                        if names.len() == 1 { "loads" } else { "load" },
                        load_words(load)
                    )
                }
            })
            .collect();
        sentences.extend(with_rows);
        sentences.join(" ")
    }
}

/// The lock on `builtin-skills.json.lock` in `folder`, held until the file
/// it returns is dropped, as `extension_prefs` locks its file.
fn lock(folder: &Path) -> Result<std::fs::File, String> {
    let path = folder.join(format!("{FILE}.lock"));
    let file = std::fs::create_dir_all(folder)
        .and_then(|()| {
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .read(true)
                .write(true)
                .open(&path)
        })
        .map_err(|error| format!("Couldn't open {} ({error})", path.display()))?;
    file.lock()
        .map_err(|error| format!("Couldn't lock {} ({error})", path.display()))?;
    Ok(file)
}

#[cfg(test)]
mod tests;
