//! A skill gives agents instructions for a particular task. Its folder
//! contains `SKILL.md` and supporting files. The Markdown file starts with
//! a name and description in YAML front matter, followed by the
//! instructions. Agents see the name and description and call `load_skill`
//! from `arko_agents` when needed. With `auto_load: true`, the instructions
//! are always present.
//!
//! Arko searches the project's `.agents/skills`, `.claude/skills`,
//! `.skills`, and `.arko/skills` in that order. It then checks `skills` in
//! Arko's folder, `~/.agents/skills`, and `~/.claude/skills`. Built-in
//! skills come last ([`builtin_skills`](crate::builtin_skills)). A matching
//! name on disk overrides a built-in skill.
//!
//! At session startup Arko includes existing skill folders and both places
//! agents can save skills, even if those don't exist yet (the project's
//! `.arko/skills` and Arko's `skills`). It reads skills at the start of
//! each turn and on every `load_skill` call. Changes apply immediately. New
//! skills appear in the list from the next conversation.
//!
//! A skill's `models` list determines which agents see it. Arko matches
//! each agent's model names ([`model_names`]), including its registry ID,
//! alias, Claude Code `cc:` names, and OpenRouter slug. An `openrouter:`
//! model also gets the plain names if listed in
//! [`OPENROUTER_EQUIVALENTS`](crate::providers::OPENROUTER_EQUIVALENTS).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use arko_agents::{
    EmbeddedSkill, InterceptedResult, InterceptionFailurePolicy, InvalidSkillPolicy,
    LOAD_SKILL_TOOL_NAME, SkillSource, SkillsConfig, TaskContext, ToolError, ToolResultInterceptor,
};
use arko_ai::{Model, Provider};
use async_trait::async_trait;
use serde_json::Value;

use crate::builtin_skills::BuiltinSkills;
use crate::providers::{self, ALIASES, CLAUDE_CODE, OPENROUTER};
use crate::skill_load::LoadSettings;

/// The project's skill folders users share, in the working directory.
const PROJECT_FOLDERS: [&str; 3] = [".agents/skills", ".claude/skills", ".skills"];
/// The user's skill folders, in the home directory.
const HOME_FOLDERS: [&str; 2] = [".agents/skills", ".claude/skills"];

/// The name of the folder agents save skills in, in the project's `.arko`
/// and in Arko's folder.
pub(crate) const SAVED_FOLDER: &str = "skills";

/// The folder agents save the project's skills in, `.arko/skills`, whether
/// it exists or not.
pub fn project_folder(workspace: &Path) -> PathBuf {
    crate::arko_dir::dir(workspace).join(SAVED_FOLDER)
}

/// The folder agents save skills for every project in, `skills` in Arko's
/// folder `root`, whether it exists or not.
pub fn user_folder(root: &Path) -> PathBuf {
    root.join(SAVED_FOLDER)
}

/// The skill folders, the project's first. A skill's name in more than one
/// is kept from the first, and the others are renamed (`name-2`). The two
/// folders agents save in are there whether they exist or not, and the
/// others when they exist.
pub fn folders(workspace: &Path, root: &Path) -> Vec<PathBuf> {
    folders_for(Some(workspace), root)
}

pub(crate) fn folders_for(workspace: Option<&Path>, root: &Path) -> Vec<PathBuf> {
    folders_in(workspace, root, home().as_deref())
}

/// The user's home directory, whose skill folders Arko reads.
pub(crate) fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
}

/// Every folder skills are read from, whether it exists or not, the
/// project's first, as [`folders_in`] lists them.
pub(crate) fn every_folder(workspace: &Path, root: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    PROJECT_FOLDERS
        .iter()
        .map(|folder| workspace.join(folder))
        .chain([project_folder(workspace), user_folder(root)])
        .chain(
            home.into_iter()
                .flat_map(|home| HOME_FOLDERS.iter().map(|folder| home.join(folder))),
        )
        .collect()
}

/// [`folders`] with the home directory `home`.
pub(crate) fn folders_in(
    workspace: Option<&Path>,
    root: &Path,
    home: Option<&Path>,
) -> Vec<PathBuf> {
    // (Each with whether it is one agents save in.)
    let candidates = workspace
        .into_iter()
        .flat_map(|workspace| {
            PROJECT_FOLDERS
                .iter()
                .map(move |folder| (workspace.join(folder), false))
                .chain(std::iter::once((project_folder(workspace), true)))
        })
        .chain(std::iter::once((user_folder(root), true)))
        .chain(home.into_iter().flat_map(|home| {
            HOME_FOLDERS
                .iter()
                .map(move |folder| (home.join(folder), false))
        }));
    let mut found: Vec<PathBuf> = Vec::new();
    let mut seen = Vec::new();
    for (folder, target) in candidates {
        let normal =
            arko_agents::utils::normalize_path(&std::path::absolute(&folder).unwrap_or(folder));
        let real = match std::fs::canonicalize(&normal) {
            Ok(real) if real.is_dir() => real,
            // (One that is there but isn't a folder is no folder of skills.)
            Ok(_) => continue,
            Err(_) if target => normal.clone(),
            Err(_) => continue,
        };
        if !seen.contains(&real) && !found.contains(&normal) {
            seen.push(real);
            found.push(normal);
        }
    }
    found
}

/// The names the agent on `model` goes by, which a skill's `models` are
/// matched against, meaning its registry ID and its aliases, those with `cc:` in
/// front in Claude Code, and on OpenRouter its `openrouter:` slug, with the
/// ID and aliases of the model the slug is in
/// [`OPENROUTER_EQUIVALENTS`](crate::providers::OPENROUTER_EQUIVALENTS) for
/// (also with a routing suffix). Another slug has only its own name.
pub fn model_names(model: &Model) -> Vec<String> {
    let plain = |id: &str| -> Vec<String> {
        std::iter::once(id.to_string())
            .chain(
                ALIASES
                    .iter()
                    .filter(|(_, registry)| *registry == id)
                    .map(|(alias, _)| alias.to_string()),
            )
            .collect()
    };
    if let Some(route) = model.openai_route {
        let prefix = providers::OpenAiAuth::from(route).prefix();
        let names = plain(&model.id);
        let routed = names.iter().map(|name| format!("{prefix}{name}"));
        return names.iter().cloned().chain(routed).collect();
    }
    match model.provider {
        Provider::ClaudeCode => {
            let names = plain(&model.id);
            let in_claude_code: Vec<String> = names
                .iter()
                .map(|name| format!("{CLAUDE_CODE}{name}"))
                .collect();
            names.into_iter().chain(in_claude_code).collect()
        }
        Provider::Antigravity => {
            let mut names = plain(&model.id);
            let name = providers::model_name(model);
            let short = providers::short_model_name(&name);
            if short != name {
                names.push(short);
            }
            names.push(name);
            names
        }
        Provider::OpenRouter => {
            let mut names = providers::openrouter_equivalent(&model.id)
                .map(plain)
                .unwrap_or_default();
            names.push(format!("{OPENROUTER}{}", model.id));
            names
        }
        _ => plain(&model.id),
    }
}

/// The built-in skills `builtin` gives, as the skill system takes them.
fn embedded(builtin: &BuiltinSkills) -> Vec<EmbeddedSkill> {
    builtin
        .given()
        .map(|skill| EmbeddedSkill::new(skill.name, skill.text))
        .collect()
}

/// The skills of `folders` and the built-in skills `builtin` gives, for no
/// agent in particular (every skill listed), and `None` without skill folders or
/// built-in skills. A folder that isn't there has no skills, without a
/// warning, so one made later is read.
pub fn config(folders: &[PathBuf], builtin: &BuiltinSkills) -> Option<SkillsConfig> {
    let embedded = embedded(builtin);
    if folders.is_empty() && embedded.is_empty() {
        return None;
    }
    Some(SkillsConfig {
        global_sources: folders
            .iter()
            .map(|folder| SkillSource {
                path: folder.display().to_string(),
                include: None,
                exclude: None,
                optional: true,
            })
            .collect(),
        embedded,
        on_invalid_skill: InvalidSkillPolicy::Warn,
        // `NotFoundHint` adds to the results that say a skill wasn't found.
        load_skill_interception: Some(InterceptionFailurePolicy::UseRawResult),
        ..Default::default()
    })
}

/// [`config`] for an agent on `model` (a model as a session saves it), meaning the
/// main agent's or, with `worker`, a worker's, which leaves out the skills
/// marked `workers: false`. Its skill list holds the skills for its model
/// ([`model_names`]), and the built-in skills `load` loads automatically on
/// that model are named in `embedded_auto_load`, which the run keeps. `load_skill`
/// is offered even without a skill to load, so that the tool list stays the
/// same when one is saved.
pub fn agent_config(
    folders: &[PathBuf],
    builtin: &BuiltinSkills,
    load: &LoadSettings,
    model: &str,
    worker: bool,
) -> Option<SkillsConfig> {
    let mut config = config(folders, builtin)?;
    config.model_names = providers::resolve_model(model)
        .map(|model| model_names(&model))
        .unwrap_or_default();
    config.embedded_auto_load = load.auto_loaded(builtin, &config.model_names);
    config.subagent = worker;
    config.offer_when_empty = true;
    Some(config)
}

/// What follows a `load_skill` result that says a skill wasn't found. The skill
/// system doesn't load a skill whose text is in the instructions under Active
/// Skills, and says it wasn't found, which looks like a broken setup. It holds
/// for every agent, whichever skills it has.
const ALREADY_LOADED: &str =
    "A skill under Active Skills in your instructions is already loaded and needs no load_skill.";

/// Adds [`ALREADY_LOADED`] after a `load_skill` result that says the skill asked
/// for wasn't found, which keeps the skills it lists. Every other result is
/// left as it is.
pub(crate) struct NotFoundHint;

#[async_trait]
impl ToolResultInterceptor for NotFoundHint {
    async fn intercept(
        &self,
        tool_name: &str,
        raw_result: &str,
        params: &HashMap<String, Value>,
        _task_context: &TaskContext<'_>,
    ) -> Result<InterceptedResult, ToolError> {
        if tool_name != LOAD_SKILL_TOOL_NAME {
            return Ok(InterceptedResult::Unchanged);
        }
        let Some(name) = params.get("name").and_then(Value::as_str).map(str::trim) else {
            return Ok(InterceptedResult::Unchanged);
        };
        // (A skill that was found has its text here instead.)
        if !raw_result.starts_with(&format!("Skill '{name}' not found")) {
            return Ok(InterceptedResult::Unchanged);
        }
        Ok(InterceptedResult::Replaced(format!(
            "{raw_result}\n\n{ALREADY_LOADED}"
        )))
    }
}

/// The skill files and folders in `folders` now, then the built-in skills
/// `builtin` gives, each with what loading makes of it, meaning the name the agents
/// load it under, or why it is skipped. Read as `list` reads them, by the
/// same code.
pub fn scan(
    folders: &[PathBuf],
    builtin: &BuiltinSkills,
    workspace: &Path,
) -> Vec<arko_agents::skill::SkillScan> {
    match config(folders, builtin) {
        None => Vec::new(),
        Some(config) => arko_agents::skill::scan(&config, workspace),
    }
}

/// The skills in `folders` now and the built-in skills `builtin` gives, meaning
/// those loaded on demand, and those always in the instructions.
#[cfg(test)]
pub fn list(
    folders: &[PathBuf],
    builtin: &BuiltinSkills,
    workspace: &Path,
) -> Result<arko_agents::SkillPromptContext, String> {
    match config(folders, builtin) {
        None => Ok(arko_agents::SkillPromptContext::default()),
        Some(config) => arko_agents::SkillManager::load(&config, workspace)
            .map(|manager| manager.prompt_context().clone())
            .map_err(|error| error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(folder: &Path, name: &str, extra: &str) {
        let dir = folder.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: The {name} skill.\n{extra}---\n\nDo {name} things.\n"),
        )
        .unwrap();
    }

    /// No built-in skill.
    fn none() -> BuiltinSkills {
        BuiltinSkills {
            none: true,
            off: Vec::new(),
        }
    }

    #[test]
    fn the_folders_that_exist_are_found_the_projects_first() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("project");
        let root = temp.path().join("arko");
        let home = temp.path().join("home");
        // The two folders agents save in are there before they exist.
        let targets = [workspace.join(".arko/skills"), root.join("skills")];
        assert_eq!(folders_in(Some(&workspace), &root, Some(&home)), targets);
        assert!(config(&[], &none()).is_none());
        skill(&workspace.join(".claude/skills"), "review", "");
        skill(&home.join(".claude/skills"), "style", "auto_load: true\n");
        skill(&root.join("skills"), "deploy", "");
        let found = folders_in(Some(&workspace), &root, Some(&home));
        assert_eq!(
            found,
            [
                workspace.join(".claude/skills"),
                workspace.join(".arko/skills"),
                root.join("skills"),
                home.join(".claude/skills")
            ]
        );
        assert_eq!(
            folders_in(None, &root, Some(&home)),
            [root.join("skills"), home.join(".claude/skills")]
        );
        // The home directory as the working directory, with each folder once.
        assert_eq!(
            folders_in(Some(&home), &root, Some(&home)),
            [
                home.join(".claude/skills"),
                home.join(".arko/skills"),
                root.join("skills")
            ]
        );

        let skills = list(&found, &none(), &workspace).unwrap();
        let names: Vec<&str> = skills
            .on_demand_skills
            .iter()
            .map(|skill| skill.name.as_str())
            .collect();
        assert_eq!(names, ["review", "deploy"]);
        assert_eq!(skills.auto_loaded_skills[0].name, "style");
        let config = config(&found, &none()).unwrap();
        assert_eq!(config.global_sources.len(), 4);
        // A folder that goes away, or isn't there yet, is no warning.
        assert!(config.global_sources.iter().all(|source| source.optional));
        assert!(config.embedded.is_empty());
        assert_eq!(config.on_invalid_skill, InvalidSkillPolicy::Warn);
        // A skill saved in a folder that wasn't there loads.
        skill(&workspace.join(".arko/skills"), "saved", "");
        let skills = list(&found, &none(), &workspace).unwrap();
        assert!(
            skills
                .on_demand_skills
                .iter()
                .any(|skill| skill.name == "saved")
        );
    }

    fn names(name: &str) -> Vec<String> {
        model_names(&providers::resolve_model(name).unwrap())
    }

    /// A model's names, meaning its ID and alias through the API, those and their
    /// `cc:` forms in Claude Code, and on OpenRouter its slug, with the ID
    /// and alias for a tabled slug, also with a routing suffix.
    #[test]
    fn each_model_goes_by_the_names_of_its_route() {
        assert_eq!(names("haiku"), ["claude-haiku-5-5", "haiku"]);
        assert_eq!(names("gpt-6.2-sol"), ["gpt-6.2-sol", "sol"]);
        assert_eq!(names("gpt-6.1-sol"), ["gpt-6.1-sol"]);
        assert_eq!(names("gemini"), ["gemini-4-carbon", "carbon", "gemini"]);
        assert_eq!(names("claude-opus-4-6"), ["claude-opus-4-6"]);
        assert_eq!(
            names("cc:haiku"),
            [
                "claude-haiku-5-5",
                "haiku",
                "cc:claude-haiku-5-5",
                "cc:haiku"
            ]
        );
        assert_eq!(
            names("openrouter:anthropic/claude-haiku-5.5"),
            [
                "claude-haiku-5-5",
                "haiku",
                "openrouter:anthropic/claude-haiku-5.5"
            ]
        );
        assert_eq!(
            names("openrouter:anthropic/claude-haiku-5.5:floor"),
            [
                "claude-haiku-5-5",
                "haiku",
                "openrouter:anthropic/claude-haiku-5.5:floor"
            ]
        );
        assert_eq!(
            names("openrouter:anthropic/claude-haiku-5.5:batch"),
            ["openrouter:anthropic/claude-haiku-5.5:batch"]
        );
    }

    fn lists(patterns: &[&str], model: &str) -> bool {
        arko_agents::skill::models_match(patterns, &names(model))
    }

    /// For every row of the table, the model's ID, its alias, and the full
    /// slug each list a skill for `openrouter:<slug>`. A lookalike slug has
    /// only its own name, so the short names and plain patterns list nothing
    /// for it, and a pattern on the full slug does.
    #[test]
    fn short_names_reach_an_openrouter_model_only_by_the_table() {
        for (id, slug) in providers::OPENROUTER_EQUIVALENTS {
            let model = format!("openrouter:{slug}");
            assert!(lists(&[id], &model), "{id} for {model}");
            assert!(lists(&[&model], &model), "{model}");
            for (alias, _) in ALIASES.iter().filter(|(_, aliased)| aliased == id) {
                assert!(lists(&[alias], &model), "{alias} for {model}");
            }
        }
        for slug in [
            "anthropic/claude-haiku-5.5-v2",
            "anthropic/claude-haiku-5.5:batch",
            "someorg/claude-haiku-5.5",
            "anthropic/claude-haiku-5.5-ft-acme",
        ] {
            let model = format!("openrouter:{slug}");
            assert_eq!(names(&model), std::slice::from_ref(&model));
            for pattern in ["haiku", "claude-haiku-*", "*haiku*", "claude-haiku-5-5"] {
                assert!(!lists(&[pattern], &model), "{pattern} for {model}");
            }
            if slug.starts_with("anthropic/") {
                assert!(lists(&["openrouter:anthropic/claude-haiku-5.5*"], &model));
            }
        }
        // The routing suffixes name the same model, as for the extra rules.
        for suffix in providers::OPENROUTER_ROUTING_SUFFIXES {
            let model = format!("openrouter:anthropic/claude-haiku-5.5{suffix}");
            assert!(lists(&["haiku"], &model), "{model}");
            assert!(lists(&["claude-haiku-*"], &model), "{model}");
        }
        // A family pattern matches related models. Claude Code requires a
        // `cc:` pattern.
        assert!(lists(&["gpt-6*"], "luna"));
        assert!(lists(&["gpt-6*"], "openrouter:openai/gpt-6.1-terra"));
        assert!(lists(
            &["openrouter:openai/gpt-6*"],
            "openrouter:openai/gpt-6-luna-pro"
        ));
        assert!(!lists(&["gpt-6*"], "openrouter:openai/gpt-6-luna-pro"));
        assert!(lists(
            &["claude-haiku-*"],
            "openrouter:anthropic/claude-haiku-4.5"
        ));
        assert!(lists(&["cc:haiku"], "cc:haiku"));
        assert!(!lists(&["cc:haiku"], "haiku"));
        assert!(!lists(
            &["cc:haiku"],
            "openrouter:anthropic/claude-haiku-5.5"
        ));
        assert!(lists(&["haiku", "luna"], "cc:haiku"));
    }

    /// A `load_skill` result that says a skill wasn't found keeps its words and
    /// the skills to load, and a note follows that a skill under Active Skills
    /// is loaded already. Every other result is as it was.
    #[tokio::test]
    async fn a_skill_not_found_is_followed_by_a_note_on_active_skills() {
        let dir = Path::new(".");
        let ask = async |tool: &str, name: Option<&str>, raw: &str| -> Option<String> {
            let params: HashMap<String, Value> = name
                .map(|name| ("name".to_string(), Value::from(name)))
                .into_iter()
                .collect();
            let context = TaskContext::new(uuid::Uuid::nil(), "Arko", "", dir);
            match NotFoundHint.intercept(tool, raw, &params, &context).await {
                Ok(InterceptedResult::Replaced(text)) => Some(text),
                Ok(InterceptedResult::Unchanged) => None,
                Err(error) => panic!("{error}"),
            }
        };
        let hint = "A skill under Active Skills in your instructions is already loaded and needs no load_skill.";
        let listed = "Skill 'prose' not found. Available skills:\n- ui-taste\n- worker-choice";
        assert_eq!(
            ask("load_skill", Some("prose"), listed).await,
            Some(format!("{listed}\n\n{hint}"))
        );
        // The name as the model wrote it, with spaces around, and a list with
        // nothing to load.
        let none = "Skill 'prose' not found. Available skills:\nNo on-demand skills are currently available.";
        assert_eq!(
            ask("load_skill", Some(" prose "), none).await,
            Some(format!("{none}\n\n{hint}"))
        );
        // A name that is no skill is told the same, with its list.
        let typo = "Skill 'proze' not found. Available skills:\n- ui-taste";
        assert_eq!(
            ask("load_skill", Some("proze"), typo).await,
            Some(format!("{typo}\n\n{hint}"))
        );
        // A skill that was found, another skill's not-found text, a call
        // without a name, and another tool's result stay as they were.
        let found = "--- BEGIN SKILL: ui-taste ---\nDo it.\n--- END SKILL: ui-taste ---";
        assert_eq!(ask("load_skill", Some("ui-taste"), found).await, None);
        assert_eq!(ask("load_skill", Some("ui-taste"), listed).await, None);
        assert_eq!(ask("load_skill", None, listed).await, None);
        assert_eq!(ask("shell", Some("prose"), listed).await, None);
    }

    /// Each agent's configuration has its own model's names, a worker's
    /// leaves out what is marked for the main agent, and both offer
    /// `load_skill` with no skill to load.
    #[test]
    fn each_agent_gets_the_skills_of_its_model() {
        let temp = tempfile::tempdir().unwrap();
        let folder = temp.path().join("skills");
        skill(&folder, "quirks", "models: haiku\n");
        skill(&folder, "lead", "workers: false\n");
        skill(&folder, "common", "");
        let folders = [folder];
        let main = agent_config(
            &folders,
            &none(),
            &crate::skill_load::NO_CHOICE,
            "opus",
            false,
        )
        .unwrap();
        assert_eq!(main.model_names, ["claude-opus-5-5", "opus"]);
        assert!(!main.subagent && main.offer_when_empty);
        assert_eq!(main.only, None);
        let worker = agent_config(
            &folders,
            &none(),
            &crate::skill_load::NO_CHOICE,
            "cc:haiku",
            true,
        )
        .unwrap();
        assert!(worker.subagent && worker.offer_when_empty);
        // Their `load_skill` results reach the interceptor that adds to a
        // result that says a skill wasn't found.
        for config in [&main, &worker] {
            assert_eq!(
                config.load_skill_interception,
                Some(InterceptionFailurePolicy::UseRawResult)
            );
        }
        let listed = |config: &SkillsConfig| -> Vec<String> {
            arko_agents::SkillManager::load(config, temp.path())
                .unwrap()
                .prompt_context()
                .on_demand_skills
                .iter()
                .map(|skill| skill.name.clone())
                .collect()
        };
        assert_eq!(listed(&main), ["common", "lead"]);
        assert_eq!(listed(&worker), ["common", "quirks"]);
        // With no skill at all, load_skill is still offered.
        let empty = agent_config(
            &[temp.path().join("none")],
            &none(),
            &crate::skill_load::NO_CHOICE,
            "opus",
            false,
        )
        .unwrap();
        let manager = arko_agents::SkillManager::load(&empty, temp.path()).unwrap();
        let mut registry = arko_agents::ToolRegistry::new();
        let mut agent = arko_agents::AgentConfig::builder(
            "main".into(),
            "Main".into(),
            arko_agents::AgentLLMConfig {
                model: providers::resolve_model("opus").unwrap(),
                generation_config: Default::default(),
            },
        )
        .role_description("A test.".into())
        .instructions("Test.".into())
        .build()
        .unwrap();
        manager.setup(&mut registry, &mut agent);
        assert!(
            agent
                .tool_config
                .available_tool_names
                .iter()
                .any(|name| name == "load_skill")
        );
    }
}
