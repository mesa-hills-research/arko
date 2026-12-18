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

/// Without a choice a skill loads as the table says, automatically for prose
/// and on demand for the others, for every model and for an agent whose model
/// has no names.
#[test]
fn without_a_choice_a_skill_loads_as_the_table_says() {
    let pre_loaded: Vec<&str> = BUILTIN
        .iter()
        .filter(|skill| skill.pre_loaded)
        .map(|skill| skill.name)
        .collect();
    assert_eq!(pre_loaded, ["prose"]);
    for skill in &BUILTIN {
        let load = if skill.pre_loaded {
            Load::Auto
        } else {
            Load::OnDemand
        };
        for names in [names_of("opus"), names_of("gemini-4-neon"), Vec::new()] {
            assert_eq!(NO_CHOICE.load_of(skill, &names), load, "{}", skill.name);
        }
    }
}

/// Checks automatic loading of prose for Claude Opus 5.5 but not Gemini 4
/// Neon. An unprefixed pattern selects the API. A `cc:` pattern selects the
/// Claude plan.
#[test]
fn a_model_pattern_decides_for_its_models_and_load_for_the_rest() {
    let api =
        settings(r#"{"prose": {"load": "on_demand", "models": {"claude-opus-5-5": "auto"}}}"#);
    assert_eq!(api.load_of(prose(), &names_of("opus")), Load::Auto);
    assert_eq!(api.load_of(prose(), &names_of("cc:opus")), Load::OnDemand);
    assert_eq!(
        api.load_of(prose(), &names_of("gemini-4-neon")),
        Load::OnDemand
    );

    let both = settings(
        r#"{"prose": {"load": "auto", "models": {"cc:opus": "on_demand", "gemini-4-neon": "on_demand"}}}"#,
    );
    assert_eq!(both.load_of(prose(), &names_of("opus")), Load::Auto);
    assert_eq!(both.load_of(prose(), &names_of("cc:opus")), Load::OnDemand);
    assert_eq!(
        both.load_of(prose(), &names_of("gemini-4-neon")),
        Load::OnDemand
    );
    // Gemini 4 Neon in Antigravity is another way of reaching it.
    assert_eq!(both.load_of(prose(), &names_of("agy:neon")), Load::Auto);
    assert_eq!(both.load_of(prose(), &names_of("sol")), Load::Auto);
    // An agent whose model has no names gets the choice for every model.
    assert_eq!(both.load_of(prose(), &[]), Load::Auto);
}

/// Each way of reaching a model has its prefix, the API none, and a pattern
/// for one never matches a model reached another way.
#[test]
fn a_pattern_names_one_way_of_reaching_a_model() {
    let cases = [
        ("opus", "opus", true),
        ("opus", "cc:opus", false),
        ("cc:opus", "cc:opus", true),
        ("claude-code:claude-opus-5-5", "cc:opus", true),
        ("CC:Opus", "cc:opus", true),
        ("cc:*", "cc:haiku", true),
        ("cc:*", "opus", false),
        ("*", "opus", true),
        ("*", "cc:opus", false),
        ("*", "agy:neon", false),
        ("agy:neon", "agy:neon", true),
        ("agy:gemini-4-*", "agy:neon", true),
        ("gemini-4-neon", "agy:neon", false),
        ("openrouter:*", "openrouter:anthropic/claude-opus-5.5", true),
        ("opus", "openrouter:anthropic/claude-opus-5.5", false),
        ("cc:", "cc:opus", false),
        ("chatgpt:sol", "chatgpt:sol", true),
        ("openai:*", "chatgpt:sol", false),
        ("openai:sol", "openai:gpt-6.2-sol", true),
    ];
    for (pattern, model, matches) in cases {
        assert_eq!(
            pattern_matches(pattern, &names_of(model)),
            matches,
            "{pattern} on {model}"
        );
    }
}

/// Checks that exact matches outrank globs and more literal characters give
/// a pattern higher priority. Conflicting matches of equal specificity load
/// on demand.
#[test]
fn the_most_specific_pattern_wins() {
    let cases = [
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
        (
            r#"{"cc:*": "auto", "cc:opus": "on_demand"}"#,
            "cc:opus",
            Load::OnDemand,
        ),
        // The ID and an alias are one entry, and when they disagree on
        // demand wins.
        (
            r#"{"claude-opus-5-5": "auto", "opus": "on_demand"}"#,
            "opus",
            Load::OnDemand,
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
    assert!(specificity("opus") > specificity("claude-opus-*"));
    assert!(specificity("claude-opus-*") > specificity("claude-*"));
    assert_eq!(specificity("cc:opus"), specificity("opus"));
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
            "prose": {"load": "always", "models": {"opus": "auto", "sol": 3, " ": "auto", "cc:": "auto", "my model": "auto"}},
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
                        models: BTreeMap::from([("claude-opus-5-5".to_string(), Load::Auto)]),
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
        "the model pattern `my model` for `prose`, with a space in it, which no model name has, so Arko skips it",
        "gives `ui-taste` a `colour`, which Arko doesn't know (it takes load and models)",
        "names `poetry`, which isn't a built-in skill (they are prose, ui-taste, and worker-choice), so Arko skips it",
        "gives `worker-choice` \"auto\", where an object with load and models goes",
    ] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
    assert_eq!(warnings.len(), 8, "{text}");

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
    // A change in another session leaves this session's copy stale.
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
        "{\n  \"prose\": {\n    \"load\": \"auto\",\n    \"models\": {\n      \"cc:claude-opus-5-5\": \"on_demand\"\n    }\n  },\n  \"ui-taste\": {\n    \"models\": {\n      \"gemini-4-neon\": \"auto\"\n    }\n  }\n}\n"
    );
    assert_eq!(LoadSettings::read(folder.path()), (written, Vec::new()));

    let cleared = LoadSettings::update(folder.path(), |settings| {
        settings.set("ui-taste", Some("gemini-4-neon"), None);
        settings.set("prose", Some("cc:opus"), None);
    })
    .unwrap();
    assert_eq!(cleared.skills.keys().collect::<Vec<_>>(), ["prose"]);
    // No temporary file is left beside it, only the lock.
    let mut entries: Vec<String> = std::fs::read_dir(folder.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    assert_eq!(entries, [FILE.to_string(), format!("{FILE}.lock")]);
}

/// Concurrent edits both survive because the second writer waits for the
/// first to finish before reading the file.
#[test]
fn sessions_changing_the_file_at_once_keep_both_changes() {
    use std::sync::mpsc::channel;
    use std::time::Duration;
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path();
    std::thread::scope(|scope| {
        let (read_tx, read_rx) = channel();
        let (go_tx, go_rx) = channel::<()>();
        let first = scope.spawn(move || {
            LoadSettings::update(folder, |settings| {
                settings.set("prose", None, Some(Load::Auto));
                read_tx.send(()).unwrap();
                // Holds the file until the second has had time to try.
                let _ = go_rx.recv_timeout(Duration::from_secs(3));
            })
            .unwrap();
        });
        read_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let second = scope.spawn(move || {
            LoadSettings::update(folder, |settings| {
                settings.set("ui-taste", None, Some(Load::Auto));
            })
            .unwrap();
        });
        std::thread::sleep(Duration::from_millis(200));
        assert!(!second.is_finished(), "the second waits for the lock");
        go_tx.send(()).unwrap();
        first.join().unwrap();
        second.join().unwrap();
    });
    let (saved, warnings) = LoadSettings::read(folder);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(
        saved.skills.keys().map(String::as_str).collect::<Vec<_>>(),
        ["prose", "ui-taste"]
    );
}

/// Two spellings of one pattern (`claude-code:` and `cc:`, another case, or
/// a model's alias and its ID) are one entry, and when they disagree on demand wins, as it does between
/// two patterns as specific. A change spells the pattern as the
/// file keeps it.
#[test]
fn two_spellings_of_a_pattern_are_one() {
    let (settings, warnings) = LoadSettings::parse(
        r#"{"prose": {"models": {"claude-code:opus": "auto", "cc:opus": "on_demand", "Sol": "auto", "sol": "auto"}}}"#,
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(
        settings.load_of(prose(), &names_of("cc:opus")),
        Load::OnDemand
    );
    assert_eq!(
        settings.skills["prose"].models,
        BTreeMap::from([
            ("cc:claude-opus-5-5".to_string(), Load::OnDemand),
            ("gpt-6.2-sol".to_string(), Load::Auto)
        ])
    );
    let mut settings = settings;
    settings.set("prose", Some(" Claude-Code:Opus "), Some(Load::Auto));
    assert_eq!(
        settings.skills["prose"].models["cc:claude-opus-5-5"],
        Load::Auto
    );
    settings.set("prose", Some("CC:OPUS"), None);
    assert!(
        !settings.skills["prose"]
            .models
            .contains_key("cc:claude-opus-5-5")
    );
    // A pattern Arko can't resolve is kept as written, lower case.
    assert_eq!(canonical("My-Model"), "my-model");
    assert_eq!(canonical("claude-code:Claude-Opus-*"), "cc:claude-opus-*");
}

/// A pattern of characters longer than a byte, where a route's prefix would
/// end inside one, is an ordinary pattern, not a crash at startup.
#[test]
fn a_pattern_of_any_characters_is_read() {
    let (settings, warnings) = LoadSettings::parse(
        r#"{"prose": {"models": {"éé": "on_demand", "ccé:x": "on_demand", "çç:é": "on_demand"}}}"#,
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(settings.skills["prose"].models.len(), 3);
    assert_eq!(settings.load_of(prose(), &names_of("opus")), Load::Auto);
    assert_eq!(canonical("ÉÉ"), "éé");
    assert_eq!(route("éé:x"), ("", "éé:x"));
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
