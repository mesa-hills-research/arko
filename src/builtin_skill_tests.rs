// End-to-end tests of the built-in skills. The agents are offered them and
// load them by name, a skill of the same name in a skill folder replaces one,
// a session leaves out those it is told to, and `/skills` and the facts say
// which they are. Each follows a path a user takes, with the mock model.
// (Included in `main`'s tests, whose helpers they use.)

use crate::builtin_skills::BuiltinSkills;
use crate::details::SkillFacts;
use crate::mock_model::{ModelServer, complete, tool_call};

/// A skill of the user's in `folder`, with `text` as its instructions.
fn own_skill(folder: &Path, name: &str, text: &str) {
    let dir = folder.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: My {name} skill.\n---\n\n{text}\n"),
    )
    .unwrap();
}

/// `harness` reads its skills from `folders`.
fn with_folders(harness: &mut Harness, folders: Vec<PathBuf>) {
    harness.details = Arc::new(details::Details::new(
        harness.session.id.clone(),
        harness.session.dir.clone(),
        harness.root.clone(),
        harness.gauges.clone(),
        None,
        folders.clone(),
        mcp::Servers::default(),
        Vec::new(),
    ));
    harness.skill_folders = folders;
}

/// The agents of `harness` as a session builds them with the skill
/// `folders` and the built-in skills `builtin` gives.
pub(super) fn configure(harness: &mut Harness, builtin: BuiltinSkills, folders: Vec<PathBuf>) {
    harness.settings.builtin_skills = builtin;
    harness.skill_folders = folders;
    let setup = providers::Setup::new(None);
    let agent_settings = AgentSettings {
        skill_folders: &harness.skill_folders.clone(),
        ..AgentSettings::for_session(&harness.settings, &setup)
    };
    harness.main_config = agents::main_config(&agent_settings).unwrap();
    harness.worker_config = agents::worker_config(&agent_settings).unwrap();
}

/// A session in `temp` with the skill `folders` and the built-in skills
/// `builtin` gives, on a model that loads the skill `load` (if any) and
/// then ends its turn. It runs one turn. Returns the requests' bodies.
async fn turn_loading(
    temp: &Path,
    builtin: BuiltinSkills,
    folders: Vec<PathBuf>,
    load: Option<&'static str>,
) -> Vec<String> {
    let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
    let server = ModelServer::start(Arc::new({
        let bodies = bodies.clone();
        move |_, body: String| {
            bodies.lock().unwrap().push(body.clone());
            Box::pin(async move {
                match load {
                    Some(name) if !body.contains("call_k1") => {
                        tool_call("k1", "load_skill", serde_json::json!({ "name": name }))
                    }
                    _ => complete("k2", "Done."),
                }
            })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp, server.client(), true);
    configure(&mut harness, builtin, folders);
    harness.open(false).unwrap();
    let end = tokio::time::timeout(
        Duration::from_secs(30),
        harness.turn(Prompt::User("Use a skill.".into()), &mut inputs),
    )
    .await
    .unwrap();
    assert!(matches!(end, TurnEnd::Answered));
    bodies.lock().unwrap().clone()
}

/// The text of the pre-loaded built-in skill, `prose`, is in the agents'
/// instructions. They see the other built-in skills' names and descriptions,
/// and load one by name like any other skill.
#[tokio::test]
async fn the_built_in_skills_are_offered_and_load_by_name() {
    let temp = tempfile::tempdir().unwrap();
    let bodies = turn_loading(
        temp.path(),
        BuiltinSkills::default(),
        Vec::new(),
        Some("ui-taste"),
    )
    .await;
    assert_eq!(bodies.len(), 2);
    for name in ["prose", "ui-taste", "worker-choice"] {
        assert!(bodies[0].contains(&format!("**{name}**")), "{name}");
    }
    assert!(
        bodies[0]
            .contains("Skills are instructions for particular kinds of work, built into Arko.")
    );
    assert!(bodies[0].contains("Load it before designing, building or reviewing a screen"));
    // (A description on folded lines reaches the agents whole.)
    assert!(bodies[0].contains("rendering of every state before any code."));
    assert!(bodies[0].contains("load_skill"));
    // Built-in skills load on demand rather than being pre-loaded.
    assert!(!bodies[0].contains("--- BEGIN SKILL: prose ---"));
    assert!(!bodies[0].contains("# Prose"));
    assert!(!bodies[0].contains("# Taste"));
    assert!(bodies[1].contains("--- BEGIN SKILL: ui-taste ---"));
    assert!(bodies[1].contains("# Taste"));
}

/// A skill of the same name in a skill folder replaces the built-in one,
/// which the agents then don't see. The folder's other skills and the
/// built-in ones that nothing replaces are all there.
#[tokio::test]
async fn a_skill_of_the_same_name_replaces_a_built_in_one() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("skills");
    own_skill(&folder, "prose", "Write the way my team does.");
    own_skill(&folder, "review", "Review a diff.");
    let bodies = turn_loading(
        temp.path(),
        BuiltinSkills::default(),
        vec![folder.clone()],
        Some("prose"),
    )
    .await;
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[0].matches("**prose**").count(), 1);
    assert!(bodies[0].contains("My prose skill."));
    assert!(!bodies[0].contains("BEGIN SKILL: prose"));
    for name in ["ui-taste", "review"] {
        assert!(bodies[0].contains(&format!("**{name}**")), "{name}");
    }
    assert!(bodies[0].contains("built into Arko and from these folders:"));
    assert!(bodies[1].contains("Write the way my team does."));
    assert!(!bodies[1].contains("# Prose"));
}

/// `worker-choice` loads on demand like `ui-taste`, and what it says is
/// there once loaded.
#[tokio::test]
async fn worker_choice_is_offered_and_loads_by_name() {
    let temp = tempfile::tempdir().unwrap();
    let bodies = turn_loading(
        temp.path(),
        BuiltinSkills::default(),
        Vec::new(),
        Some("worker-choice"),
    )
    .await;
    assert_eq!(bodies.len(), 2);
    assert!(bodies[0].contains("**worker-choice**"));
    assert!(bodies[0].contains("Load it before starting a worker or saving a worker profile."));
    assert!(!bodies[0].contains("# Choosing a worker"));
    assert!(bodies[1].contains("--- BEGIN SKILL: worker-choice ---"));
    assert!(bodies[1].contains("# Choosing a worker"));
    assert!(bodies[1].contains("## Billing comes first"));
}

/// The note `load_skill` adds to a result that says a skill wasn't found.
const NOTE: &str =
    "A skill under Active Skills in your instructions is already loaded and needs no load_skill.";

/// A skill whose text is in the instructions, under Active Skills, can't be
/// loaded again, and the skill system says it wasn't found. Asked for it, or
/// for a name that is no skill, `load_skill` keeps that answer and the skills
/// to load, and adds a note that a skill under Active Skills is loaded already.
/// A skill that loads is as it was.
#[tokio::test]
async fn a_not_found_answer_ends_with_a_note_on_active_skills() {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("skills");
    let always = folder.join("always-on");
    std::fs::create_dir_all(&always).unwrap();
    std::fs::write(
        always.join("SKILL.md"),
        "---\nname: always-on\ndescription: Always loaded.\nauto_load: true\n---\n\nAlways active.\n",
    )
    .unwrap();
    let bodies = turn_loading(
        temp.path(),
        BuiltinSkills::default(),
        vec![folder.clone()],
        Some("always-on"),
    )
    .await;
    assert_eq!(bodies.len(), 2);
    assert!(bodies[0].contains("--- BEGIN SKILL: always-on ---"));
    let answer = format!(
        "Skill 'always-on' not found. Available skills:\\n- prose\\n- ui-taste\\n- worker-choice\\n\\n{NOTE}"
    );
    assert!(bodies[1].contains(&answer), "{}", bodies[1]);
    // A name that is no skill is told the same, with the skills to load.
    let bodies = turn_loading(
        temp.path(),
        BuiltinSkills::default(),
        vec![folder.clone()],
        Some("proze"),
    )
    .await;
    assert!(bodies[1].contains("Skill 'proze' not found. Available skills:"));
    assert!(bodies[1].contains(NOTE), "{}", bodies[1]);
    // A skill that loads has its text and no note.
    let bodies = turn_loading(
        temp.path(),
        BuiltinSkills::default(),
        vec![folder],
        Some("ui-taste"),
    )
    .await;
    assert!(bodies[1].contains("--- BEGIN SKILL: ui-taste ---"));
    assert!(!bodies[1].contains(NOTE) && !bodies[1].contains("not found"));
}

/// A session left without some or all built-in skills doesn't offer them,
/// and without any skill has no Skills section and no `load_skill`.
#[tokio::test]
async fn left_out_built_in_skills_are_not_offered() {
    let temp = tempfile::tempdir().unwrap();
    let one = BuiltinSkills {
        none: false,
        off: vec!["prose".into()],
    };
    let bodies = turn_loading(temp.path(), one, Vec::new(), None).await;
    assert!(bodies[0].contains("**ui-taste**"));
    assert!(!bodies[0].contains("BEGIN SKILL"));
    assert!(!bodies[0].contains("# Prose"));
    let none = BuiltinSkills {
        none: true,
        off: Vec::new(),
    };
    let bodies = turn_loading(temp.path(), none.clone(), Vec::new(), None).await;
    assert!(!bodies[0].contains("BEGIN SKILL"));
    assert!(!bodies[0].contains("**ui-taste**"));
    assert!(!bodies[0].contains("# Skills"));
    assert!(!bodies[0].contains("load_skill"));
    // The user's own skills still come, without a word about built-in ones.
    let folder = temp.path().join("skills");
    own_skill(&folder, "review", "Review a diff.");
    let bodies = turn_loading(temp.path(), none, vec![folder], None).await;
    assert!(bodies[0].contains("**review**"));
    assert!(bodies[0].contains("from these folders:"));
    assert!(!bodies[0].contains("built into Arko"));
}

/// What a front end reads of the skills, meaning which are built in, which a skill
/// of the user's replaces and from where, and which are left out.
#[tokio::test]
async fn the_facts_say_which_skills_are_built_in_and_which_are_left_out() {
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
    let folder = temp.path().join("skills");
    own_skill(&folder, "review", "Review a diff.");
    own_skill(&folder, "ui-taste", "Mine.");
    with_folders(&mut harness, vec![folder.clone()]);
    harness.settings.builtin_skills = BuiltinSkills {
        none: false,
        off: vec!["prose".into()],
    };
    harness.publish_details();
    let facts = harness.details.skills().unwrap();
    assert_eq!(facts.builtin_off, ["prose"]);
    let skills: Vec<(&str, bool, Option<PathBuf>)> = facts
        .skills
        .iter()
        .map(|skill| {
            (
                skill.name.as_str(),
                skill.builtin,
                skill.replaces_builtin.clone(),
            )
        })
        .collect();
    assert_eq!(
        skills,
        [
            ("review", false, None),
            ("ui-taste", false, Some(folder.join("ui-taste"))),
            ("worker-choice", true, None),
        ]
    );
    assert_eq!(facts.skills[0].path, Some(folder.join("review")));
    assert_eq!(facts.skills[2].path, None);
    // With every built-in skill on and no replacement, they follow the
    // folders' skills, the pre-loaded one last.
    with_folders(&mut harness, Vec::new());
    harness.settings.builtin_skills = BuiltinSkills::default();
    harness.publish_details();
    let facts = harness.details.skills().unwrap();
    assert!(facts.builtin_off.is_empty());
    let skills: Vec<(&str, bool, bool)> = facts
        .skills
        .iter()
        .map(|skill| (skill.name.as_str(), skill.builtin, skill.always))
        .collect();
    assert_eq!(
        skills,
        [
            ("prose", true, false),
            ("ui-taste", true, false),
            ("worker-choice", true, false),
        ]
    );
    assert!(facts.skills.iter().all(|skill: &SkillFacts| {
        skill.replaces_builtin.is_none() && !skill.description.is_empty()
    }));
}

/// Prints to a list of lines.
#[derive(Clone, Default)]
struct Printed(Arc<Mutex<Vec<String>>>);

impl crate::ui::Printer for Printed {
    fn print(&mut self, text: String) -> Result<(), ()> {
        self.0
            .lock()
            .unwrap()
            .extend(text.lines().map(str::to_string));
        Ok(())
    }
}

/// `/skills` has a line for each skill with its name, description and where
/// it comes from, the descriptions cut to fit the width (counted in
/// columns, so wide characters take two) and the folders shortened when the
/// width is narrow, and names the built-in skills left out. The banner
/// counts only the user's own.
#[tokio::test]
async fn skills_lists_each_skill_with_its_description_and_where_it_comes_from() {
    use unicode_width::UnicodeWidthStr;

    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _inputs, _sender) = harness(temp.path(), LLMClient::new(), true);
    let printed = Printed::default();
    harness.output = Arc::new(Output::new(Some(Box::new(printed.clone())), false));
    let folder = temp.path().join("skills");
    own_skill(&folder, "ui-taste", "Mine.");
    let skill_file = |name: &str, description: &str, extra: &str| {
        let dir = folder.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: {description}\n{extra}---\n\n{name}.\n"),
        )
        .unwrap();
        dir
    };
    let always = skill_file("always-on", "My always-on skill.", "auto_load: true\n");
    let wide = skill_file("wide", &"日本語".repeat(34), "");
    with_folders(&mut harness, vec![folder.clone()]);
    harness.settings.builtin_skills = BuiltinSkills {
        none: false,
        off: vec!["worker-choice".into()],
    };
    harness.publish_details();
    harness.list_skills_within(160);
    let text = printed.0.lock().unwrap().join("\n");
    let lines: Vec<&str> = text.lines().collect();
    // By name, the names in a column of their own, and no line over the width.
    let names = ["always-on", "prose", "ui-taste", "wide"];
    for (line, name) in lines.iter().zip(names) {
        assert!(line.starts_with(&format!("{name:<9}  ")), "{text}");
    }
    assert!(lines.iter().all(|line| line.width() <= 160), "{text}");
    // Each says where it is, in a column of its own (the built-in ones that
    // they are built in), and nothing says what replaces what.
    let places = [
        format!("{}, always loaded", always.display()),
        "built in".to_string(),
        folder.join("ui-taste").display().to_string(),
        wide.display().to_string(),
    ];
    for (line, place) in lines.iter().zip(&places) {
        assert!(line.ends_with(&format!("  {place}")), "{text}");
        assert_eq!(line.width() - place.width(), lines[0].width() - places[0].width(), "{text}");
    }
    // A description is whole or cut with an ellipsis, wide characters too.
    assert!(lines[0].contains("  My always-on skill. "), "{text}");
    assert!(lines[1].contains("…  built in"), "{text}");
    assert!(lines[2].contains("  My ui-taste skill. "), "{text}");
    assert!(lines[3].contains("…  "), "{text}");
    assert!(!lines[3].contains(&"日本語".repeat(34)), "{text}");
    assert_eq!(lines[4], "Built-in skills left out (worker-choice).", "{text}");
    assert_eq!(lines.len(), 5, "{text}");
    // Of the four skills, the three in the folder are the user's own.
    assert_eq!(harness.header(None).tools, ["3 skills"]);

    // On a narrow terminal the folders lose their leading folders, so each
    // skill still has a line.
    printed.0.lock().unwrap().clear();
    harness.list_skills_within(78);
    let text = printed.0.lock().unwrap().join("\n");
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.iter().all(|line| line.width() <= 78), "{text}");
    assert!(lines[0].contains("  …/"), "{text}");
    assert!(
        lines[0].ends_with("/skills/always-on, always loaded"),
        "{text}"
    );
    assert_eq!(lines.len(), 5, "{text}");

    printed.0.lock().unwrap().clear();
    harness.settings.builtin_skills = BuiltinSkills {
        none: true,
        off: Vec::new(),
    };
    with_folders(&mut harness, Vec::new());
    harness.publish_details();
    harness.list_skills();
    let text = printed.0.lock().unwrap().join("\n");
    assert!(text.starts_with("No skills."), "{text}");
    assert!(
        text.contains("Built-in skills left out (prose, ui-taste, worker-choice)."),
        "{text}"
    );
    assert!(harness.header(None).tools.is_empty());
}

/// A path under the home directory is written with a `~`.
#[test]
fn a_path_in_the_home_directory_is_written_with_a_tilde() {
    let home = Path::new("/home/ada");
    let skill = home.join(".claude/skills/review");
    assert_eq!(
        with_tilde(&skill, Some(home)),
        Path::new("~").join(".claude/skills/review").display().to_string()
    );
    assert_eq!(with_tilde(&skill, None), skill.display().to_string());
    assert_eq!(
        with_tilde(Path::new("/srv/skills/review"), Some(home)),
        "/srv/skills/review"
    );
}

/// A conversation saved with the built-in skills resumes after some were
/// left out and after their text changed (as a newer Arko's would), with
/// the skills it was saved with. A resumed session doesn't tell its agents
/// they lack skills they never had.
#[tokio::test]
async fn a_saved_conversation_resumes_after_the_built_in_skills_changed() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
    let server = ModelServer::start(Arc::new({
        let bodies = bodies.clone();
        move |_, body: String| {
            bodies.lock().unwrap().push(body);
            Box::pin(async { complete("k1", "Done.") })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    configure(&mut harness, BuiltinSkills::default(), Vec::new());
    harness.open(false).unwrap();
    let end = harness
        .turn(Prompt::User("First.".into()), &mut inputs)
        .await;
    assert!(matches!(end, TurnEnd::Answered));
    harness.crew.as_ref().unwrap().shutdown().await;

    // Another Arko builds its agents with one skill left out and another's
    // text changed.
    let one = BuiltinSkills {
        none: false,
        off: vec!["ui-taste".into()],
    };
    configure(&mut harness, one, Vec::new());
    let skills = harness.main_config.skills_config.as_mut().unwrap();
    assert_eq!(skills.embedded.len(), 2);
    skills.embedded[0] = arko_agents::EmbeddedSkill::new(
        "prose",
        "---\nname: prose\ndescription: Reworded for a later Arko.\nauto_load: true\n---\n\nNew text.\n",
    );
    harness.open(true).unwrap();
    harness.start_new_workers();
    assert!(harness.unoffered.is_none(), "{:?}", harness.unoffered);
    let end = harness
        .turn(Prompt::User("Second.".into()), &mut inputs)
        .await;
    assert!(matches!(end, TurnEnd::Answered));
    let bodies = bodies.lock().unwrap().clone();
    let resumed = bodies
        .iter()
        .rfind(|body| body.contains("Second."))
        .unwrap();
    assert!(resumed.contains("**ui-taste**"), "left out later");
    assert!(resumed.contains("**prose**"));
    assert!(resumed.contains("How to write anything someone reads"));
    assert!(!resumed.contains("Reworded for a later Arko."));
    assert!(!resumed.contains("New text."));
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// What the last command said.
fn last_said(feed: &remote::Feed) -> String {
    shown(feed)
        .into_iter()
        .rev()
        .find(|(kind, _, _)| kind == "output" || kind == "notice")
        .map(|(_, text, _)| text)
        .unwrap_or_default()
}

/// The built-in skills `config`'s agent gets.
fn given(config: &arko_agents::AgentConfig) -> Vec<String> {
    config
        .skills_config
        .iter()
        .flat_map(|skills| skills.embedded.iter())
        .map(|skill| skill.name.clone())
        .collect()
}

/// `/builtin-skills` says what the agents get and changes it, for all the
/// built-in skills or one by name. Before the conversation starts the agents
/// are built again, and the clients read the choice from the status.
#[tokio::test]
async fn builtin_skills_sets_what_the_agents_get_before_the_conversation_starts() {
    let temp = tempfile::tempdir().unwrap();
    let server =
        ModelServer::start(Arc::new(|_, _| Box::pin(async { complete("k1", "Done.") }))).await;
    let (mut harness, _inputs, _sender) = harness(temp.path(), server.client(), true);
    assert!(harness.live_command("/builtin-skills", Source::Terminal));
    assert_eq!(
        last_said(&harness.feed),
        "Built-in skills are off, so the agents get none of them. /builtin-skills on or off changes all of them, /builtin-skills NAME on or off one, and /builtin-skills NAME auto or on-demand [MODEL] how one loads."
    );
    assert!(harness.live_command("/builtin-skills on", Source::Terminal));
    assert_eq!(last_said(&harness.feed), "Built-in skills are now on.");
    assert_eq!(
        given(&harness.main_config),
        ["prose", "ui-taste", "worker-choice"]
    );
    assert!(harness.live_command("/builtin-skills prose off", Source::Terminal));
    assert_eq!(last_said(&harness.feed), "prose is now off.");
    assert_eq!(given(&harness.main_config), ["ui-taste", "worker-choice"]);
    assert_eq!(given(&harness.worker_config), ["ui-taste", "worker-choice"]);
    assert!(harness.live_command("/builtin-skills", Source::Terminal));
    assert!(
        last_said(&harness.feed).starts_with(
            "Built-in skills are on, so the agents get ui-taste and worker-choice. prose is left out. They load on demand on every model. /builtin-skills"
        ),
        "{}",
        last_said(&harness.feed)
    );
    assert!(harness.live_command("/builtin-skills ui-taste off", Source::Terminal));
    assert_eq!(last_said(&harness.feed), "ui-taste is now off.");
    assert_eq!(given(&harness.main_config), ["worker-choice"]);
    assert!(harness.live_command("/builtin-skills", Source::Terminal));
    assert!(
        last_said(&harness.feed).starts_with(
            "Built-in skills are on, so the agents get worker-choice. prose and ui-taste are left out."
        ),
        "{}",
        last_said(&harness.feed)
    );
    let saved = harness.session.load_settings().unwrap().builtin_skills;
    assert_eq!(saved, harness.settings.builtin_skills);
    assert_eq!(saved.off, ["prose", "ui-taste"]);
    let live = remote::Meter::read(harness.gauges.as_ref()).settings;
    assert!(live.builtin_skills);
    let listed: Vec<(&str, bool)> = live
        .builtin_skill_list
        .iter()
        .map(|skill| (skill.name.as_str(), skill.on))
        .collect();
    assert_eq!(
        listed,
        [
            ("prose", false),
            ("ui-taste", false),
            ("worker-choice", true)
        ]
    );
    assert!(harness.live_command("/builtin-skills prose off", Source::Terminal));
    assert_eq!(last_said(&harness.feed), "prose is off already.");
    assert!(harness.live_command("/builtin-skills prose on", Source::Web));
    assert!(
        last_said(&harness.feed).starts_with("Changed from the web page. prose is now on."),
        "{}",
        last_said(&harness.feed)
    );
    // Off for all leaves each name's own switch as it was.
    assert!(harness.live_command("/builtin-skills worker-choice off", Source::Terminal));
    assert!(harness.live_command("/builtin-skills off", Source::Terminal));
    assert!(given(&harness.main_config).is_empty());
    assert!(harness.live_command("/builtin-skills prose on", Source::Terminal));
    assert_eq!(last_said(&harness.feed), "prose is on already.");
    assert!(harness.live_command("/builtin-skills ui-taste on", Source::Terminal));
    assert_eq!(
        last_said(&harness.feed),
        "ui-taste is now on. Built-in skills are off, so the agents get none until you turn them on."
    );
    assert!(harness.settings.builtin_skills.none);
    for (bad, said) in [
        (
            "pros off",
            "pros isn't a built-in skill. They are prose, ui-taste, and worker-choice.",
        ),
        (
            "ponytail off",
            "ponytail isn't a built-in skill. They are prose, ui-taste, and worker-choice.",
        ),
        (
            "maybe",
            "/builtin-skills takes on or off, a built-in skill's name and on or off, such as /builtin-skills prose off, or a name and auto, on-demand or default with a model or none, such as /builtin-skills prose auto cc:opus.",
        ),
    ] {
        assert!(harness.live_command(&format!("/builtin-skills {bad}"), Source::Terminal));
        assert_eq!(last_said(&harness.feed), said, "{bad}");
    }
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// The built-in skills `config`'s agent has in its instructions from the
/// start.
fn auto_loaded(config: &arko_agents::AgentConfig) -> Vec<String> {
    config
        .skills_config
        .as_ref()
        .map(|skills| skills.embedded_auto_load.clone())
        .unwrap_or_default()
}

/// `/builtin-skills NAME auto|on-demand [MODEL]` and `NAME default [MODEL]`
/// set how a built-in skill loads, on every model or on one way of reaching
/// a model, in builtin-skills.json in Arko's folder. Before the
/// conversation starts the agents are built again, and `/builtin-skills`
/// says each skill's choice.
#[tokio::test]
async fn builtin_skills_sets_how_a_skill_loads_per_model() {
    let temp = tempfile::tempdir().unwrap();
    let server =
        ModelServer::start(Arc::new(|_, _| Box::pin(async { complete("k1", "Done.") }))).await;
    let (mut harness, _inputs, _sender) = harness(temp.path(), server.client(), true);
    assert!(harness.live_command("/builtin-skills on", Source::Terminal));
    let main = providers::model_name(&providers::resolve_model(&harness.settings.main.model).unwrap());
    let file = harness.root.join(crate::skill_load::FILE);
    let say = |harness: &mut Harness, command: &str| {
        assert!(harness.live_command(command, Source::Terminal));
        last_said(&harness.feed)
    };
    assert_eq!(
        say(&mut harness, "/builtin-skills prose auto"),
        "prose now loads automatically on every model without a row of its own."
    );
    assert_eq!(auto_loaded(&harness.main_config), ["prose"]);
    assert_eq!(auto_loaded(&harness.worker_config), ["prose"]);
    assert_eq!(
        say(&mut harness, "/builtin-skills prose auto"),
        "prose loads automatically on every model without a row of its own already."
    );
    assert_eq!(
        say(&mut harness, "/builtin-skills prose on-demand cc:opus"),
        "prose now loads on demand on claude-opus-5-5 on the Claude plan."
    );
    assert_eq!(
        say(&mut harness, "/builtin-skills ui-taste auto opus"),
        "ui-taste now loads automatically on claude-opus-5-5 by API key."
    );
    assert_eq!(
        say(&mut harness, &format!("/builtin-skills worker-choice auto {main}")),
        format!(
            "worker-choice now loads automatically on {}.",
            crate::skill_load::describe_pattern(&main)
        )
    );
    assert!(auto_loaded(&harness.main_config).contains(&"worker-choice".to_string()));
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(written["prose"]["load"], "auto");
    assert_eq!(written["prose"]["models"]["cc:claude-opus-5-5"], "on_demand");
    assert_eq!(written["ui-taste"]["models"]["claude-opus-5-5"], "auto");
    let listing = say(&mut harness, "/builtin-skills");
    assert!(
        listing.contains(
            "prose loads automatically on models without a row, on demand on claude-opus-5-5 on the Claude plan."
        ),
        "{listing}"
    );
    assert!(
        listing.contains(
            "ui-taste loads on demand on models without a row, automatically on claude-opus-5-5 by API key."
        ),
        "{listing}"
    );
    // The clients read the choice from the status.
    let live = remote::Meter::read(harness.gauges.as_ref()).settings;
    let prose = &live.builtin_skill_list[0];
    assert_eq!((prose.name.as_str(), prose.load.as_str()), ("prose", "auto"));
    assert_eq!(
        prose.models,
        [remote::ModelLoadSetting {
            pattern: "cc:claude-opus-5-5".into(),
            model: "claude-opus-5-5".into(),
            route: "Claude plan".into(),
            load: "on_demand".into(),
        }]
    );
    assert_eq!(
        say(&mut harness, "/builtin-skills prose default cc:opus"),
        "prose has no row for claude-opus-5-5 on the Claude plan now, so it loads automatically there."
    );
    assert_eq!(
        say(&mut harness, "/builtin-skills prose default cc:opus"),
        "prose has no row for claude-opus-5-5 on the Claude plan."
    );
    assert_eq!(
        say(&mut harness, "/builtin-skills prose default"),
        "prose now loads as Arko does by default, on demand, on every model without a row of its own."
    );
    assert_eq!(
        say(&mut harness, "/builtin-skills prose auto claude-*"),
        "prose now loads automatically on claude-* by API key."
    );
    for (bad, said) in [
        (
            "prose auto nosuchmodel",
            "nosuchmodel isn't a model Arko knows. /model lists them, and a pattern with * names several.",
        ),
        (
            "poetry auto",
            "poetry isn't a built-in skill. They are prose, ui-taste, and worker-choice.",
        ),
        (
            "prose always",
            "/builtin-skills takes on or off, a built-in skill's name and on or off, such as /builtin-skills prose off, or a name and auto, on-demand or default with a model or none, such as /builtin-skills prose auto cc:opus.",
        ),
    ] {
        assert_eq!(say(&mut harness, &format!("/builtin-skills {bad}")), said, "{bad}");
    }
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// A session in `temp` for the `/builtin-skills` tests that need no turn.
async fn quiet_session(temp: &Path) -> (Harness, ModelServer) {
    let server =
        ModelServer::start(Arc::new(|_, _| Box::pin(async { complete("k1", "Done.") }))).await;
    let (harness, _inputs, _sender) = harness(temp, server.client(), true);
    (harness, server)
}

/// A row the file has under a model's alias is the same row as the
/// command's, so `default` removes it.
#[tokio::test]
async fn default_removes_a_row_the_file_has_under_an_alias() {
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _server) = quiet_session(temp.path()).await;
    let file = harness.root.join(crate::skill_load::FILE);
    std::fs::write(&file, r#"{"prose":{"models":{"cc:opus":"auto"}}}"#).unwrap();
    harness.skill_load = crate::skill_load::LoadSettings::read(&harness.root).0;
    assert!(harness.live_command("/builtin-skills prose default cc:opus", Source::Terminal));
    assert_eq!(
        last_said(&harness.feed),
        "prose has no row for claude-opus-5-5 on the Claude plan now, so it loads on demand there."
    );
    assert!(crate::skill_load::LoadSettings::read(&harness.root).0.skills.is_empty());
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// A row the clients show can be changed and removed by the pattern they
/// read, also for a model Arko no longer knows; a new row still needs a
/// model Arko knows or a pattern.
#[tokio::test]
async fn a_row_for_a_model_arko_no_longer_knows_can_be_changed_and_removed() {
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _server) = quiet_session(temp.path()).await;
    let file = harness.root.join(crate::skill_load::FILE);
    std::fs::write(&file, r#"{"prose":{"models":{"Old-Model-Id":"auto"}}}"#).unwrap();
    harness.skill_load = crate::skill_load::LoadSettings::read(&harness.root).0;
    harness.publish_models();
    let live = remote::Meter::read(harness.gauges.as_ref()).settings;
    let pattern = live.builtin_skill_list[0].models[0].pattern.clone();
    assert_eq!(pattern, "old-model-id");
    assert!(harness.live_command(&format!("/builtin-skills prose on-demand {pattern}"), Source::Terminal));
    assert_eq!(
        last_said(&harness.feed),
        "prose now loads on demand on old-model-id by API key."
    );
    assert!(harness.live_command(&format!("/builtin-skills prose default {pattern}"), Source::Terminal));
    assert_eq!(last_said(&harness.feed), "prose has no row for old-model-id by API key now.");
    assert!(crate::skill_load::LoadSettings::read(&harness.root).0.skills.is_empty());
    assert!(harness.live_command("/builtin-skills prose auto old-model-id", Source::Terminal));
    assert_eq!(
        last_said(&harness.feed),
        "old-model-id isn't a model Arko knows. /model lists them, and a pattern with * names several."
    );
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// A command goes by the file as it is, not by the session's older copy:
/// one that another session undid since is made again, and the session
/// takes the file's choices.
#[tokio::test]
async fn a_command_goes_by_the_file_as_another_session_left_it() {
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _server) = quiet_session(temp.path()).await;
    assert!(harness.live_command("/builtin-skills prose auto", Source::Terminal));
    crate::skill_load::LoadSettings::update(&harness.root, |settings| {
        settings.set("prose", None, Some(crate::skill_load::Load::OnDemand));
        settings.set("ui-taste", None, Some(crate::skill_load::Load::Auto));
    })
    .unwrap();
    assert!(harness.live_command("/builtin-skills prose auto", Source::Terminal));
    assert_eq!(
        last_said(&harness.feed),
        "prose now loads automatically on every model without a row of its own."
    );
    let prose = crate::builtin_skills::find("prose").unwrap();
    let ui = crate::builtin_skills::find("ui-taste").unwrap();
    let file = crate::skill_load::LoadSettings::read(&harness.root).0;
    assert_eq!(file.load_of(prose, &[]), crate::skill_load::Load::Auto);
    assert_eq!(harness.skill_load, file);
    assert_eq!(harness.skill_load.load_of(ui, &[]), crate::skill_load::Load::Auto);
    // The same again changes nothing, and says so.
    assert!(harness.live_command("/builtin-skills prose auto", Source::Terminal));
    assert_eq!(
        last_said(&harness.feed),
        "prose loads automatically on every model without a row of its own already."
    );
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// With a pattern's row and a model's row as its exception, `default`
/// says how the skill loads on the model after, and the listing names
/// both rows.
#[tokio::test]
async fn a_row_under_a_pattern_is_said_as_it_is() {
    let temp = tempfile::tempdir().unwrap();
    let (mut harness, _server) = quiet_session(temp.path()).await;
    assert!(harness.live_command("/builtin-skills on", Source::Terminal));
    for command in [
        "/builtin-skills prose auto claude-*",
        "/builtin-skills prose on-demand opus",
        "/builtin-skills",
    ] {
        assert!(harness.live_command(command, Source::Terminal));
    }
    let listing = last_said(&harness.feed);
    assert!(
        listing.contains(
            "prose loads on demand on models without a row, automatically on claude-* by API key and on demand on claude-opus-5-5 by API key."
        ),
        "{listing}"
    );
    assert!(harness.live_command("/builtin-skills prose default opus", Source::Terminal));
    assert_eq!(
        last_said(&harness.feed),
        "prose has no row for claude-opus-5-5 by API key now, so it loads automatically there."
    );
    assert!(harness.live_command("/builtin-skills prose default claude-*", Source::Terminal));
    assert_eq!(
        last_said(&harness.feed),
        "prose has no row for claude-* by API key now."
    );
    harness.crew.as_ref().unwrap().shutdown().await;
}

/// After the conversation has started, a change to the built-in skills
/// reaches the workflow at once. The conversation going on keeps its skills,
/// a new conversation gets the change, and the session saves it.
#[tokio::test]
async fn a_change_to_the_built_in_skills_after_the_start_reaches_the_next_conversation() {
    let temp = tempfile::tempdir().unwrap();
    let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
    let server = ModelServer::start(Arc::new({
        let bodies = bodies.clone();
        move |_, body: String| {
            bodies.lock().unwrap().push(body);
            Box::pin(async { complete("k1", "Done.") })
        }
    }))
    .await;
    let (mut harness, mut inputs, _sender) = harness(temp.path(), server.client(), true);
    assert!(harness.live_command("/builtin-skills on", Source::Terminal));
    let mut say = async |harness: &mut Harness, text: &str| {
        let end = harness.turn(Prompt::User(text.into()), &mut inputs).await;
        assert!(matches!(end, TurnEnd::Answered));
        bodies.lock().unwrap().last().unwrap().clone()
    };
    let first = say(&mut harness, "First.").await;
    assert!(first.contains("**worker-choice**"));
    assert!(harness.live_command("/builtin-skills worker-choice off", Source::Terminal));
    assert_eq!(
        last_said(&harness.feed),
        "worker-choice is now off. The conversation going on keeps its skills. New workers and new conversations get the change."
    );
    let going_on = say(&mut harness, "Second.").await;
    assert!(going_on.contains("**worker-choice**"), "kept");
    harness.new_conversation();
    let new = say(&mut harness, "Third.").await;
    assert!(!new.contains("**worker-choice**"), "left out");
    assert!(new.contains("**ui-taste**"));
    assert_eq!(
        harness.session.load_settings().unwrap().builtin_skills.off,
        ["worker-choice"]
    );
    harness.crew.as_ref().unwrap().shutdown().await;
}
