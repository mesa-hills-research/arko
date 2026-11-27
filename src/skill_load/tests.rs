//! Tests of how built-in skills load per model, and of their file.

use super::*;
use crate::builtin_skills::{BUILTIN, BuiltinSkills};

/// The names an agent on `model` goes by, as the session gives them.
fn names_of(model: &str) -> Vec<String> {
    crate::skills::model_names(&crate::providers::resolve_model(model).unwrap())
}

fn prose() -> &'static Builtin {
    find("prose").unwrap()
}

fn settings(json: &str) -> LoadSettings {
    let (settings, warnings) = LoadSettings::parse(json);
    assert!(warnings.is_empty(), "{warnings:?}");
    settings
}

/// Without a choice a skill loads as the table says, on demand for each
/// built-in skill today, for every model and for an agent whose model has no
/// names.
#[test]
fn without_a_choice_a_skill_loads_as_the_table_says() {
    for skill in &BUILTIN {
        assert!(!skill.pre_loaded, "{}", skill.name);
        for names in [names_of("opus"), names_of("gemini-4-neon"), Vec::new()] {
            assert_eq!(NO_CHOICE.load_of(skill, &names), Load::OnDemand);
        }
    }
    let table_auto = Builtin {
        name: "prose",
        text: "",
        pre_loaded: true,
    };
    assert_eq!(
        NO_CHOICE.load_of(&table_auto, &names_of("opus")),
        Load::Auto
    );
}

/// The owner's example: prose auto-loaded for Claude Opus 5.5 and not for
/// Gemini 4 Neon, and the API told apart from the Claude plan with `cc:`.
#[test]
fn a_model_pattern_decides_for_its_models_and_load_for_the_rest() {
    let opus_only = settings(r#"{"prose": {"models": {"claude-opus-5-5": "auto"}}}"#);
    assert_eq!(opus_only.load_of(prose(), &names_of("opus")), Load::Auto);
    // A plain pattern matches the model on the plan too.
    assert_eq!(opus_only.load_of(prose(), &names_of("cc:opus")), Load::Auto);
    assert_eq!(
        opus_only.load_of(prose(), &names_of("gemini-4-neon")),
        Load::OnDemand
    );

    let api_only = settings(
        r#"{"prose": {"load": "auto", "models": {"cc:opus": "on_demand", "gemini-4-neon": "on_demand"}}}"#,
    );
    assert_eq!(api_only.load_of(prose(), &names_of("opus")), Load::Auto);
    assert_eq!(
        api_only.load_of(prose(), &names_of("cc:opus")),
        Load::OnDemand
    );
    assert_eq!(
        api_only.load_of(prose(), &names_of("gemini-4-neon")),
        Load::OnDemand
    );
    assert_eq!(api_only.load_of(prose(), &names_of("sol")), Load::Auto);
    // An agent whose model has no names gets the choice for every model.
    assert_eq!(api_only.load_of(prose(), &[]), Load::Auto);
}

/// The most specific pattern wins: one with a prefix over one without, one
/// without wildcards over a glob, and a longer glob over a shorter one. Two
/// as specific that disagree give on demand.
#[test]
fn the_most_specific_pattern_wins() {
    let cases = [
        (
            r#"{"opus": "on_demand", "cc:opus": "auto"}"#,
            "cc:opus",
            Load::Auto,
        ),
        (
            r#"{"opus": "auto", "cc:*": "on_demand"}"#,
            "cc:opus",
            Load::OnDemand,
        ),
        (
            r#"{"claude-*": "on_demand", "claude-opus-5-5": "auto"}"#,
            "opus",
            Load::Auto,
        ),
        (
            r#"{"claude-*": "auto", "claude-opus-*": "on_demand"}"#,
            "opus",
            Load::OnDemand,
        ),
        (
            r#"{"claude-*": "on_demand", "claude-opus-*": "auto"}"#,
            "opus",
            Load::Auto,
        ),
        // The ID and an alias, as specific as each other.
        (
            r#"{"claude-opus-5-5": "auto", "opus": "on_demand"}"#,
            "opus",
            Load::Auto,
        ),
        (
            r#"{"opus": "auto", "OPUS": "on_demand"}"#,
            "opus",
            Load::OnDemand,
        ),
    ];
    for (models, model, expected) in cases {
        let settings = settings(&format!(r#"{{"prose": {{"models": {models}}}}}"#));
        assert_eq!(
            settings.load_of(prose(), &names_of(model)),
            expected,
            "{models} on {model}"
        );
    }
    assert!(specificity("cc:opus") > specificity("opus"));
    assert!(specificity("opus") > specificity("claude-opus-*"));
    assert!(specificity("claude-opus-*") > specificity("claude-*"));
    assert!(specificity("cc:*") > specificity("claude-opus-5-5"));
    assert!(!specificity("*:x").0, "a wildcard isn't a prefix");
}

/// The list a configuration gets has the skills that load automatically and
/// that the session gives, in the table's order.
#[test]
fn the_auto_loaded_list_leaves_out_the_skills_turned_off() {
    let settings = settings(
        r#"{"prose": {"load": "auto"}, "worker-choice": {"models": {"opus": "auto"}}, "ui-taste": {"load": "on_demand"}}"#,
    );
    let all = BuiltinSkills::default();
    assert_eq!(
        settings.auto_loaded(&all, &names_of("opus")),
        ["prose", "worker-choice"]
    );
    assert_eq!(
        settings.auto_loaded(&all, &names_of("gemini-4-neon")),
        ["prose"]
    );
    let (no_prose, _) = BuiltinSkills::new(false, &["prose".into()], "x");
    assert_eq!(
        settings.auto_loaded(&no_prose, &names_of("opus")),
        ["worker-choice"]
    );
    let (none, _) = BuiltinSkills::new(true, &[], "x");
    assert!(settings.auto_loaded(&none, &names_of("opus")).is_empty());
}

/// A mistake in the file is passed over with a warning that says what and
/// why, and the rest still counts.
#[test]
fn a_mistake_in_the_file_is_skipped_with_a_warning() {
    let (settings, warnings) = LoadSettings::parse(
        r#"{
            "prose": {"load": "always", "models": {"opus": "auto", "sol": 3, " ": "auto"}},
            "ui-taste": {"load": "On-Demand", "colour": "red"},
            "poetry": {"load": "auto"},
            "worker-choice": "auto"
        }"#,
    );
    assert_eq!(
        settings,
        LoadSettings {
            skills: BTreeMap::from([
                (
                    "prose".to_string(),
                    SkillLoad {
                        load: None,
                        models: BTreeMap::from([("opus".to_string(), Load::Auto)]),
                    }
                ),
                (
                    "ui-taste".to_string(),
                    SkillLoad {
                        load: Some(Load::OnDemand),
                        models: BTreeMap::new(),
                    }
                ),
            ])
        }
    );
    let text = warnings.join("\n");
    for expected in [
        "builtin-skills.json gives `prose` the load \"always\", which isn't auto or on_demand, so Arko skips it",
        "builtin-skills.json gives `prose` on `sol` the load 3,",
        "an empty model pattern for `prose`",
        "gives `ui-taste` a `colour`, which Arko doesn't know (it takes load and models)",
        "names `poetry`, which isn't a built-in skill (they are prose, ui-taste, and worker-choice), so Arko skips it",
        "gives `worker-choice` \"auto\", where an object with load and models goes",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    assert_eq!(warnings.len(), 6, "{text}");

    for bad in ["{", "[]"] {
        let (settings, warnings) = LoadSettings::parse(bad);
        assert_eq!(settings, LoadSettings::default());
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("every built-in skill loads as it does by default"),
            "{warnings:?}"
        );
    }
}

/// No file is no choice and no warning. A change reads the file again, so
/// another session's change since is kept, writes what it read back in the
/// file's own shape, and drops a skill left with no choice.
#[test]
fn a_change_is_made_to_the_file_as_it_is_now() {
    let folder = tempfile::tempdir().unwrap();
    assert_eq!(LoadSettings::read(folder.path()), Default::default());

    let first = LoadSettings::update(folder.path(), |settings| {
        settings.set("prose", None, Some(Load::Auto));
    })
    .unwrap();
    assert_eq!(first.load_of(prose(), &names_of("sol")), Load::Auto);
    // Another session sets a model's choice; this one's copy is older.
    LoadSettings::update(folder.path(), |settings| {
        settings.set("prose", Some("cc:opus"), Some(Load::OnDemand));
    })
    .unwrap();
    let written = LoadSettings::update(folder.path(), |settings| {
        settings.set("ui-taste", Some(" gemini-4-neon "), Some(Load::Auto));
    })
    .unwrap();
    let text = std::fs::read_to_string(folder.path().join(FILE)).unwrap();
    assert_eq!(
        text,
        "{\n  \"prose\": {\n    \"load\": \"auto\",\n    \"models\": {\n      \"cc:opus\": \"on_demand\"\n    }\n  },\n  \"ui-taste\": {\n    \"models\": {\n      \"gemini-4-neon\": \"auto\"\n    }\n  }\n}\n"
    );
    assert_eq!(LoadSettings::read(folder.path()), (written, Vec::new()));

    let cleared = LoadSettings::update(folder.path(), |settings| {
        settings.set("ui-taste", Some("gemini-4-neon"), None);
        settings.set("prose", Some("cc:opus"), None);
    })
    .unwrap();
    assert_eq!(cleared.skills.keys().collect::<Vec<_>>(), ["prose"]);
    // No temporary file is left beside it.
    let entries: Vec<_> = std::fs::read_dir(folder.path()).unwrap().collect();
    assert_eq!(entries.len(), 1);
}

#[test]
fn a_load_is_named_as_the_file_spells_it_and_read_as_typed() {
    for (word, load) in [
        ("auto", Some(Load::Auto)),
        ("Auto-load", Some(Load::Auto)),
        ("on_demand", Some(Load::OnDemand)),
        ("on-demand", Some(Load::OnDemand)),
        ("on demand", Some(Load::OnDemand)),
        ("always", None),
    ] {
        assert_eq!(Load::from_word(word), load, "{word}");
    }
    assert_eq!(Load::OnDemand.name(), "on_demand");
    assert_eq!(
        serde_json::to_string(&Load::OnDemand).unwrap(),
        "\"on_demand\""
    );
}
