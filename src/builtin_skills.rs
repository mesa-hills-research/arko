//! The skills built into Arko, general advice on writing, interfaces and
//! choosing workers, held in the program so no file is needed. They are listed with the skills of the
//! skill folders, a skill of the same name in those folders replaces one, and
//! `ARKO_BUILTIN_SKILLS`, `ARKO_BUILTIN_SKILLS_OFF`, their flags and
//! `/builtin-skills` leave them out (see `BuiltinSkills`). An app reads their
//! names with [`names`].
//!
//! Each is the `SKILL.md` in its folder here, and `BUILTIN` below lists them.
//! Whether one loads automatically (its whole text in the instructions) or on
//! demand is the user's choice, per model ([`crate::skill_load`]), and `pre_loaded`
//! decides where there is none.

use serde::{Deserialize, Serialize};

use crate::Harness;
use crate::agents::{MAIN, WORKER};
use crate::remote::Source;

/// A skill built into Arko.
pub(crate) struct Builtin {
    /// Its name, also the name of its folder here.
    pub name: &'static str,
    /// Its `SKILL.md`, the name and description in front matter, then the
    /// instructions. It never says `auto_load`, since how the skill loads is
    /// chosen per agent (`SkillsConfig::embedded_auto_load`).
    pub text: &'static str,
    /// It loads automatically where the user hasn't chosen
    /// ([`crate::skill_load`]): its text is in the agents' instructions, which
    /// costs its tokens in every conversation. Else the agents load it with
    /// `load_skill` when a task calls for it, and see only its description.
    pub pre_loaded: bool,
}

/// The built-in skills, in the order they are listed.
pub(crate) const BUILTIN: [Builtin; 3] = [
    Builtin {
        name: "prose",
        text: include_str!("builtin_skills/prose/SKILL.md"),
        pre_loaded: false,
    },
    Builtin {
        name: "ui-taste",
        text: include_str!("builtin_skills/ui-taste/SKILL.md"),
        pre_loaded: false,
    },
    Builtin {
        name: "worker-choice",
        text: include_str!("builtin_skills/worker-choice/SKILL.md"),
        pre_loaded: false,
    },
];

impl Builtin {
    /// What the skill is for, the `description` in its front matter (on one
    /// line, or on the indented lines after `description: >`).
    #[cfg(any(test, feature = "tui"))]
    pub fn description(&self) -> String {
        let mut lines = self
            .text
            .lines()
            .skip_while(|line| !line.starts_with("description:"));
        let first = lines.next().unwrap_or_default()["description:".len()..].trim();
        if first != ">" {
            return first.to_string();
        }
        let folded: Vec<&str> = lines
            .take_while(|line| line.starts_with(' '))
            .map(str::trim)
            .collect();
        folded.join(" ")
    }
}

/// The name of the setting for whether the agents get the built-in skills
/// at all, and the line under it. The terminal and the web page show both.
pub const SETTING_NAME: &str = "Built-in skills";
pub const SETTING_ABOUT: &str = "Off leaves out all of them, whatever the rows below say.";

/// What a change does once the conversation has started.
pub const AFTER_START: &str =
    "The conversation going on keeps its skills. New workers and new conversations get the change.";

/// The built-in skills' names, in the order they are listed. These are the
/// names `Options::builtin_skills_off` takes.
pub fn names() -> [&'static str; BUILTIN.len()] {
    BUILTIN.map(|skill| skill.name)
}

/// The name of the built-in skill `name`, if there is one.
pub(crate) fn find(name: &str) -> Option<&'static Builtin> {
    BUILTIN.iter().find(|skill| skill.name == name)
}

/// Which built-in skills a session gives its agents, meaning all but those turned
/// off. It is a session setting, kept with the session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BuiltinSkills {
    /// None of them (`ARKO_BUILTIN_SKILLS=0`, `--no-builtin-skills`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub none: bool,
    /// These by name (`ARKO_BUILTIN_SKILLS_OFF`, `--no-builtin-skill`). A
    /// name no skill has, such as one a later version dropped, is passed
    /// over.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub off: Vec<String>,
}

impl BuiltinSkills {
    /// Every built-in skill on.
    pub fn is_all(&self) -> bool {
        *self == Self::default()
    }

    /// The setting `none` and `off` make of `from`'s words, with a warning
    /// for each name no built-in skill has. A session skips such a name and
    /// goes on, since one that a later version dropped is no reason to
    /// refuse a session.
    pub fn new(none: bool, off: &[String], from: &str) -> (Self, Vec<String>) {
        let mut kept: Vec<String> = Vec::new();
        let mut warnings: Vec<String> = Vec::new();
        for name in off
            .iter()
            .map(|name| name.trim())
            .filter(|name| !name.is_empty())
        {
            if find(name).is_none() {
                warnings.push(format!(
                    "{from} names `{name}`, which isn't a built-in skill (they are {}), so Arko skips it",
                    crate::and_list(&names())
                ));
            } else if !kept.iter().any(|seen| seen == name) {
                kept.push(name.to_string());
            }
        }
        (Self { none, off: kept }, warnings)
    }

    /// Whether the agents get the built-in skill `name`.
    pub fn gives(&self, name: &str) -> bool {
        !self.none && !self.off.iter().any(|off| off == name)
    }

    /// The built-in skills the agents get.
    pub fn given(&self) -> impl Iterator<Item = &'static Builtin> + '_ {
        BUILTIN.iter().filter(|skill| self.gives(skill.name))
    }

    /// The names of the built-in skills turned off.
    pub fn left_out(&self) -> Vec<&'static str> {
        BUILTIN
            .iter()
            .filter(|skill| !self.gives(skill.name))
            .map(|skill| skill.name)
            .collect()
    }
}

/// What `/builtin-skills` takes, for a reply to words it doesn't.
fn usage() -> String {
    "/builtin-skills takes on or off, a built-in skill's name and on or off, such as /builtin-skills prose off, or a name and auto, on-demand or default with a model or none, such as /builtin-skills prose auto cc:opus.".to_string()
}

impl Harness {
    /// `/builtin-skills`, typed at the prompt, sent from the page or chosen
    /// in the settings, it says which built-in skills the agents get, or with
    /// `on` or `off` (all of them) or a name and `on` or `off` (one) changes
    /// that. Before the conversation starts the agents are built again.
    /// After it the running workflow gives the main agent and the workers
    /// the new skills for the runs that start from now on, and the
    /// conversation going on keeps its own.
    pub(crate) fn builtin_skills_command(&mut self, argument: &str, source: Source) {
        let before = self.settings.builtin_skills.clone();
        let result = self.builtin_skills_request(argument);
        let changed = before != self.settings.builtin_skills;
        self.setting_reply(result, source, changed);
    }

    fn builtin_skills_request(&mut self, argument: &str) -> Result<String, String> {
        let words: Vec<&str> = argument.split_whitespace().collect();
        let mut choice = self.settings.builtin_skills.clone();
        let (subject, is, on) = match words.as_slice() {
            [] => return Ok(self.builtin_skills_line()),
            [state @ ("on" | "off")] => {
                choice.none = *state == "off";
                ("Built-in skills", "are", *state == "on")
            }
            [name, state @ ("on" | "off")] => {
                if find(name).is_none() {
                    return Err(format!(
                        "{name} isn't a built-in skill. They are {}.",
                        crate::and_list(&names())
                    ));
                }
                let listed = choice.off.iter().any(|off| off == name);
                if *state == "off" && !listed {
                    choice.off.push(name.to_string());
                } else if *state == "on" {
                    choice.off.retain(|off| off != name);
                }
                (*name, "is", *state == "on")
            }
            [name, word] | [name, word, _] if *word != "on" && *word != "off" => {
                if find(name).is_none() {
                    return Err(format!(
                        "{name} isn't a built-in skill. They are {}.",
                        crate::and_list(&names())
                    ));
                }
                return self.skill_load_request(name, word, words.get(2).copied());
            }
            _ => return Err(usage()),
        };
        let state = if on { "on" } else { "off" };
        if choice == self.settings.builtin_skills {
            return Ok(format!("{subject} {is} {state} already."));
        }
        let mut settings = self.settings.clone();
        settings.builtin_skills = choice;
        let mut text = format!("{subject} {is} now {state}.");
        if settings.builtin_skills.none && words.len() == 2 {
            text.push_str(
                " Built-in skills are off, so the agents get none until you turn them on.",
            );
        }
        if self.conversation_started() {
            self.settings = settings;
            self.save_session();
            self.publish_models();
            self.give_new_skills();
            text.push(' ');
            text.push_str(AFTER_START);
        } else {
            self.rebuild_agents(settings)?;
        }
        Ok(text)
    }

    /// Gives the running workflow's main agent and workers the skills the
    /// session's choices make, for the runs that start from now on, and new
    /// workers on another model the same choices. The conversation going on
    /// keeps its own.
    fn give_new_skills(&mut self) {
        // Each agent's own, for the skills of its model.
        let skills = |model: &str, worker: bool| {
            crate::skills::agent_config(
                &self.skill_folders,
                &self.settings.builtin_skills,
                &self.skill_load,
                model,
                worker,
            )
        };
        let main = (MAIN, skills(&self.settings.main.model, false));
        let workers = (self.settings.max_workers > 0)
            .then(|| (WORKER, skills(&self.settings.worker.model, true)));
        for (agent, skills) in [main].into_iter().chain(workers) {
            if let Err(error) = self.workflow().set_agent_skills(agent, skills) {
                log::warn!("could not give the {agent} agent its new skills: {error}");
            }
        }
        // What a start on another model chooses from.
        self.start_new_workers();
    }

    /// `/builtin-skills NAME auto|on-demand [MODEL]` and `NAME default
    /// [MODEL]`: how the built-in skill `name` loads, on every model or on
    /// the models `model` names, kept in `builtin-skills.json` for every
    /// session. Before the conversation starts the agents are built again,
    /// and after it the runs that start from now on get the change.
    fn skill_load_request(
        &mut self,
        name: &str,
        word: &str,
        model: Option<&str>,
    ) -> Result<String, String> {
        let load = match word {
            "default" => None,
            word => Some(crate::skill_load::Load::from_word(word).ok_or_else(usage)?),
        };
        // A model Arko knows, or a pattern; a row the file has already is
        // taken as it is, also for a model Arko no longer knows.
        let known = model.map(crate::skill_load::pattern_for);
        let pattern = match &known {
            Some(Ok(pattern)) => Some(pattern.clone()),
            Some(Err(_)) => model.map(crate::skill_load::canonical),
            None => None,
        };
        let skill = find(name).expect("the caller checked the name");
        let place = pattern.as_deref().map(crate::skill_load::describe_pattern);
        // Whether the file had the choice already, decided on the file as it
        // is, under its lock, since another session may have changed it.
        let mut had = false;
        let mut refused = None;
        let root = self.root.clone();
        let written = crate::blocking(|| {
            crate::skill_load::LoadSettings::update(&root, |settings| {
                if let Some(Err(why)) = &known
                    && !settings.has_row(name, pattern.as_deref().unwrap_or_default())
                {
                    refused = Some(why.clone());
                    return;
                }
                let before = settings.clone();
                settings.set(name, pattern.as_deref(), load);
                had = *settings == before;
            })
        })?;
        if let Some(why) = refused {
            return Err(why);
        }
        // The session's copy may be older than the file, so it takes the
        // file's even when this change was there already.
        let changed = written != self.skill_load;
        self.skill_load = written;
        let loads = |load| crate::skill_load::load_words(load);
        // How the skill loads on the model `pattern` names, when it names one
        // model.
        let there = pattern
            .as_deref()
            .filter(|pattern| !pattern.contains(['*', '?']))
            .and_then(|pattern| crate::providers::resolve_model(pattern).ok())
            .map(|model| {
                self.skill_load
                    .load_of(skill, &crate::skills::model_names(&model))
            });
        let mut text = match (&place, load, had) {
            (Some(place), None, true) => format!("{name} has no row for {place}."),
            (place, Some(_), true) => format!(
                "{name} loads {} {} already.",
                loads(self.skill_load.load_on(skill, pattern.as_deref())),
                place.as_deref().map_or(
                    "on every model without a row of its own".to_string(),
                    |place| { format!("on {place}") }
                )
            ),
            (None, None, true) => format!(
                "{name} loads as Arko does by default already, {}.",
                loads(self.skill_load.load_on(skill, None))
            ),
            (None, Some(load), false) => format!(
                "{name} now loads {} on every model without a row of its own.",
                loads(load)
            ),
            (None, None, false) => format!(
                "{name} now loads as Arko does by default, {}, on every model without a row of its own.",
                loads(self.skill_load.load_on(skill, None))
            ),
            (Some(place), Some(load), false) => {
                format!("{name} now loads {} on {place}.", loads(load))
            }
            (Some(place), None, false) => match there {
                Some(load) => format!(
                    "{name} has no row for {place} now, so it loads {} there.",
                    loads(load)
                ),
                None => format!("{name} has no row for {place} now."),
            },
        };
        if !changed {
            return Ok(text);
        }
        self.publish_models();
        if self.conversation_started() {
            self.give_new_skills();
            text.push(' ');
            text.push_str(AFTER_START);
        } else {
            self.rebuild_agents(self.settings.clone())?;
        }
        self.publish_details();
        Ok(text)
    }

    /// Which built-in skills the agents get, as `/builtin-skills` says it.
    fn builtin_skills_line(&self) -> String {
        let choice = &self.settings.builtin_skills;
        let given: Vec<&str> = choice.given().map(|skill| skill.name).collect();
        let mut text = if choice.none {
            "Built-in skills are off, so the agents get none of them.".to_string()
        } else if given.is_empty() {
            "Built-in skills are on, but every one is left out.".to_string()
        } else {
            let mut text = format!(
                "Built-in skills are on, so the agents get {}.",
                crate::and_list(&given)
            );
            let left_out = choice.left_out();
            if !left_out.is_empty() {
                text.push_str(&format!(
                    " {} {} left out.",
                    crate::and_list(&left_out),
                    if left_out.len() == 1 { "is" } else { "are" }
                ));
            }
            text
        };
        if !given.is_empty() {
            text.push(' ');
            text.push_str(&self.skill_load.describe(choice));
        }
        text.push_str(
            " /builtin-skills on or off changes all of them, /builtin-skills NAME on or off one, and /builtin-skills NAME auto or on-demand [MODEL] how one loads.",
        );
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `name` line of a skill's front matter.
    fn front_matter_name(text: &str) -> Option<String> {
        let mut lines = text.lines();
        assert_eq!(lines.next(), Some("---"), "front matter opens the file");
        for line in lines {
            if line == "---" {
                return None;
            }
            if let Some(value) = line.strip_prefix("name: ") {
                return Some(value.to_string());
            }
        }
        panic!("front matter closes");
    }

    /// Each text names itself as its folder does and describes when to
    /// load it. The table, not the text, says whether it is pre-loaded.
    #[test]
    fn each_text_has_its_folders_name_and_a_description() {
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/builtin_skills");
        let mut folders: Vec<String> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        folders.sort();
        let mut names: Vec<&str> = BUILTIN.iter().map(|skill| skill.name).collect();
        names.sort();
        assert_eq!(folders, names, "every folder is in the table");
        for skill in &BUILTIN {
            let on_disk = std::fs::read_to_string(folder.join(skill.name).join("SKILL.md"));
            assert_eq!(on_disk.unwrap(), skill.text, "{}", skill.name);
            assert_eq!(front_matter_name(skill.text).as_deref(), Some(skill.name));
            let description = skill.description();
            assert!(
                description.contains("Load it before") || description.contains("Use it for"),
                "{} says when to load it",
                skill.name
            );
            assert!(!skill.text.contains("auto_load"), "the table decides");
        }
        assert!(
            BUILTIN[0].text.contains("\n# Prose\n")
                && BUILTIN[1].text.contains("\n# Taste\n")
                && BUILTIN[2].text.contains("\n# Choosing a worker\n")
        );
    }

    /// A description on the lines after `description: >` reads as one.
    #[test]
    fn a_description_on_folded_lines_is_read_as_one() {
        let ui_taste = find("ui-taste").unwrap().description();
        assert!(ui_taste.starts_with(
            "Checks for anything a person sees in an interface, graphical or terminal"
        ));
        assert!(ui_taste.ends_with("rendering of every state before any code."));
        assert!(!ui_taste.contains('\n'));
        let one_line = find("prose").unwrap().description();
        assert!(one_line.starts_with("How to write anything someone reads"));
    }

    /// The texts teach plain prose, and are written in it. Their examples
    /// of what to avoid sit in quotes, in tables and in code.
    #[test]
    fn the_texts_follow_their_own_rules() {
        for skill in &BUILTIN {
            assert!(!skill.text.contains("; "), "{} has a semicolon", skill.name);
            for line in skill.text.lines() {
                for prefix in ["Note:", "Tip:", "Warning:", "Important:"] {
                    assert!(!line.starts_with(prefix), "{}: {line}", skill.name);
                }
                // A heading never ends in a colon, nor does a list item.
                if line.starts_with('#') || line.starts_with("- ") {
                    assert!(!line.ends_with(':'), "{}: {line}", skill.name);
                }
            }
            // It is general advice, with no one person, project or date.
            for word in ["owner", "Arko", "arko_", "mhr_"] {
                assert!(!skill.text.contains(word), "{} has {word}", skill.name);
            }
            assert!(
                !skill
                    .text
                    .split(|c: char| !c.is_ascii_digit())
                    .any(|number| number.len() == 4 && number.starts_with("20")),
                "{} has a date",
                skill.name
            );
        }
    }

    /// A built-in skill loads on demand unless the choice for the agent's
    /// model loads it automatically, which puts its whole text in the
    /// instructions. The skill's text is the same either way.
    #[test]
    fn the_choice_for_the_agents_model_puts_a_skill_in_the_instructions() {
        let (load, warnings) = crate::skill_load::LoadSettings::parse(
            r#"{"prose": {"models": {"opus": "auto", "cc:opus": "auto"}}, "ui-taste": {"load": "auto", "models": {"cc:*": "on_demand"}}}"#,
        );
        assert!(warnings.is_empty(), "{warnings:?}");
        let loads = |load: &crate::skill_load::LoadSettings, model: &str| {
            let config =
                crate::skills::agent_config(&[], &BuiltinSkills::default(), load, model, false)
                    .unwrap();
            assert!(
                config
                    .embedded
                    .iter()
                    .all(|skill| !skill.content.contains("auto_load"))
            );
            let manager =
                arko_agents::SkillManager::load(&config, std::path::Path::new(".")).unwrap();
            let context = manager.prompt_context();
            let auto: Vec<String> = context
                .auto_loaded_skills
                .iter()
                .map(|skill| skill.name.clone())
                .collect();
            let on_demand: Vec<String> = context
                .on_demand_skills
                .iter()
                .map(|skill| skill.name.clone())
                .collect();
            (auto, on_demand)
        };
        assert_eq!(
            loads(&load, "opus"),
            (
                vec!["prose".to_string(), "ui-taste".to_string()],
                vec!["worker-choice".to_string()]
            )
        );
        assert_eq!(
            loads(&load, "cc:opus"),
            (
                vec!["prose".to_string()],
                vec!["ui-taste".to_string(), "worker-choice".to_string()]
            )
        );
        assert_eq!(
            loads(&load, "gemini-4-neon"),
            (
                vec!["ui-taste".to_string()],
                vec!["prose".to_string(), "worker-choice".to_string()]
            )
        );
        let (auto, on_demand) = loads(&crate::skill_load::NO_CHOICE, "opus");
        assert!(auto.is_empty());
        assert_eq!(on_demand, names());
    }

    /// `worker-choice` loads on demand and respects the session's worker
    /// billing instead of overriding it.
    #[test]
    fn worker_choice_follows_the_sessions_worker_billing() {
        let skill = find("worker-choice").unwrap();
        assert!(!skill.pre_loaded);
        let text = skill.text.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(text.contains("following the session's worker billing"));
        assert!(!text.contains("Ask even when the session's worker billing"));
    }

    #[test]
    fn the_choice_leaves_out_all_or_some_by_name() {
        let all = BuiltinSkills::default();
        assert!(all.is_all());
        assert!(all.left_out().is_empty());
        assert_eq!(all.given().count(), BUILTIN.len());
        let (none, warnings) = BuiltinSkills::new(true, &[], "x");
        assert!(warnings.is_empty());
        assert!(!none.is_all());
        assert_eq!(none.left_out(), ["prose", "ui-taste", "worker-choice"]);
        assert!(!none.gives("prose"));
        let (one, _) =
            BuiltinSkills::new(false, &[" prose".into(), "prose".into(), "".into()], "x");
        assert_eq!(one.off, ["prose"]);
        assert_eq!(one.left_out(), ["prose"]);
        assert!(one.gives("ui-taste") && !one.gives("prose"));
    }

    /// A name no built-in skill has is skipped, with a warning that says
    /// where it came from, and the names around it still count.
    #[test]
    fn a_name_that_is_not_a_built_in_skill_is_skipped_with_a_warning() {
        let (typo, warnings) = BuiltinSkills::new(
            false,
            &["pros".into(), "ui-taste".into()],
            "--no-builtin-skill",
        );
        assert_eq!(typo.off, ["ui-taste"]);
        assert_eq!(
            warnings,
            [
                "--no-builtin-skill names `pros`, which isn't a built-in skill (they are prose, ui-taste, and worker-choice), so Arko skips it"
            ]
        );
        // Names an older version had.
        for old_name in ["arko-taste", "ponytail"] {
            let (old, warnings) =
                BuiltinSkills::new(false, &[old_name.into()], "ARKO_BUILTIN_SKILLS_OFF");
            assert!(old.off.is_empty());
            assert_eq!(
                warnings,
                [format!(
                    "ARKO_BUILTIN_SKILLS_OFF names `{old_name}`, which isn't a built-in skill (they are prose, ui-taste, and worker-choice), so Arko skips it"
                )]
            );
        }
    }

    #[test]
    fn the_choice_is_saved_only_when_it_differs() {
        assert_eq!(
            serde_json::to_string(&BuiltinSkills::default()).unwrap(),
            "{}"
        );
        // A name no skill has now, such as one an older version had, is
        // passed over.
        let kept: BuiltinSkills =
            serde_json::from_str(r#"{"off":["ui-taste","ponytail","user-facing-prose"]}"#).unwrap();
        assert!(kept.gives("prose") && !kept.gives("ui-taste"));
        assert_eq!(kept.left_out(), ["ui-taste"]);
        let dropped_only: BuiltinSkills = serde_json::from_str(r#"{"off":["ponytail"]}"#).unwrap();
        assert!(dropped_only.left_out().is_empty());
        assert_eq!(dropped_only.given().count(), BUILTIN.len());
        let none: BuiltinSkills = serde_json::from_str(r#"{"none":true}"#).unwrap();
        assert!(none.given().next().is_none());
    }
}
