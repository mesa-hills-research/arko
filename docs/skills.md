# Skills

A skill is a folder with a `SKILL.md`, which starts with a name and a description in YAML front
matter and goes on with instructions. The agents see each skill's name and description, and load one
with `load_skill` when a task calls for it. A skill with `auto_load: true` in its front matter is
always in their instructions instead.

Arko reads skills from the project's `.agents/skills`, `.claude/skills`, `.skills` and
`.arko/skills`, from `skills` in Arko's folder, and from `~/.agents/skills` and `~/.claude/skills`.
When two skills share a name, the first one read keeps it and the other loads as `name-2`. `/skills`
lists them with their descriptions and folders, and `/skills NAME` shows one with its files.

A worker has the skills of the agent that started it, or fewer when that agent says so. See
[Skills and MCP servers for a worker](worker-profiles.md#skills-and-mcp-servers-for-a-worker).

## Skills for some models

Two more fields of the front matter decide who sees a skill.

| Field | Effect |
|---|---|
| `models` | The models whose agents list the skill, one name or a list. Other agents can still load it by name. |
| `workers: false` | Only the main agent gets the skill. |

An entry of `models` is matched against the whole name, ignoring case, and `*` and `?` work as in
file names. An exact ID such as `claude-haiku-5-5` pins the skill to that release, and a short name
or pattern such as `haiku` or `gpt-6*` follows the family. `cc:haiku` reaches only Haiku in Claude
Code. A plain name reaches a model on OpenRouter only through Arko's table of the slugs OpenRouter
gives the models Arko knows, so `haiku` lists the skill for `openrouter:anthropic/claude-haiku-5.5`
and not for another publisher's lookalike. For any other slug, write the pattern against it, such as
`openrouter:openai/gpt-6*`. `/skills` shows the models after a skill's folder ("for haiku"), and
"main agent only" for `workers: false`. Claude Code itself ignores both fields in a folder it
shares with Arko.

## Skills the agent saves

The main agent saves a skill with `add_skill`, from a folder or Markdown file it wrote outside the
skill folders, a `.zip` or `.skill` bundle, or an https URL of one. A skill for the project goes in
its `.arko/skills`, which git ignores unless you say otherwise (see
[the .arko folder](arko-folder.md)). A skill for every project goes in `skills` in Arko's folder.
It updates a skill an agent saved with `edit_skill`, from a whole new version, in the same scope.
`add_skill` refuses a name an agent's skill has, and `edit_skill` one none has.

| Save or update | Asks you |
|---|---|
| For every project | Always |
| From a URL | Always |
| With `auto_load: true` | Always |
| For the project, in a [general folder](arko-folder.md#general-folders) | Always |
| For the project | Only with `review-skills` on (see [Approvals](approvals.md#what-asks-first)) |

A skill with `auto_load: true` loads into every new conversation, so its request says so, and Arko
refuses it when no one can answer. An update that turns `auto_load` off asks as any other update
does.

`review-skills` covers the saves made with `add_skill` and `edit_skill`, while a skill folder an agent writes into the
project with its file tools or the shell loads like any other project file, as before.

The [approval tray](approvals.md) shows the skill's text and files, where it came from and who gets
it. An update shows as one, with the files it adds, removes and changes and the changed lines of
`SKILL.md`. Arko checks the skill before it asks and refuses one with a link, more than
200 files or more than 1 MB, or the name of a skill you made. A skill an agent saved counts as
yours once a folder was put in its place. Nothing is written before you approve, and what's saved is
the copy the tray showed, even if the source changes meanwhile. If a skill of that name appears
while you decide, or the skill an update replaces is edited, Arko doesn't save it and the agent asks
again. An edit in the last moment keeps the old skill's folder, hidden beside the new one, and the
agent is told where. An agent's skill you filled with more than 1,000 files and folders or 16 MB
isn't updated. A
`.arko`, `.arko/skills` or `skills` folder that is a link is refused, so a save can't land outside
its place. The agent's `load_skill` finds the skill at once, and its skill list shows it from the
next conversation. A skill with `auto_load: true` loads into every conversation from the next one on
instead. Workers started after the save get it unless it says `workers: false`.

Arko records each save in `agent-added.json` in its folder, so `/skills` marks the skill "added by
the agent" with the day, and `/skills NAME` says why and from where. The agent's `remove_skill` and
your `/skills remove NAME` remove only such a skill, without asking. Delete your own skills by hand.

## Built-in skills

Arko has three skills built in, so no files are needed.

| Skill | For |
|---|---|
| `prose` | Everything the agents write, from UI text and messages to READMEs, docs and commit messages |
| `ui-taste` | Anything a person sees in an interface, graphical or terminal, designed, built or reviewed against seventeen checks |
| `worker-choice` | Choosing a worker's model, effort and billing, within what `/worker-billing` allows |

By default, `prose` is in the agents' instructions, and they load the others on demand like any
other skill. `/skills` lists them all as built in.

A skill that is always in the instructions, under Active Skills, is loaded already, and `load_skill`
doesn't load it again. When `load_skill` finds no skill of the name asked for, its answer ends with a
note saying so, in case the name is one of those.

### Choose how one loads

A built-in skill can load automatically, with its whole text in the agents' instructions from the
start, or on demand, for every model or for some. Loading automatically costs the skill's tokens in
every conversation and every worker on those models. The choice is in `builtin-skills.json` in
Arko's folder:

```json
{
  "prose": {
    "load": "on_demand",
    "models": { "claude-opus-5-5": "auto", "cc:claude-opus-5-5": "on_demand" }
  }
}
```

`load` is `auto` or `on_demand`, for every model that `models` doesn't name. A pattern in `models`
names a model by its ID or short name, with `*` and `?` as wildcards, and one way of reaching it:
without a prefix by API key, `cc:` in Claude Code on the Claude plan, `agy:` in Antigravity and
`openrouter:` on OpenRouter. So `claude-opus-5-5` is Opus by API key and `cc:claude-opus-5-5` Opus on
the plan, and a choice for both takes both. When several patterns match, the most specific wins: a
name beats a pattern with wildcards, and a longer pattern beats a shorter one. Two as specific that
disagree give on demand. Changes from two sessions at once both stay.

`/builtin-skills prose auto` and `/builtin-skills prose on-demand` set the choice for every model,
`/builtin-skills prose auto cc:opus` one for a model (a model Arko knows is kept under its ID, so
`cc:opus` as `cc:claude-opus-5-5`, and a pattern with `*` as written), and `/builtin-skills prose
default cc:opus` takes that one away. `/builtin-skills` says each skill's choice. A change reaches
new workers and conversations at once, here and in sessions that start later.

A session reads the file when it starts, and says what in it it skips. Each conversation and each
worker keeps the choice it started with, also when it's resumed, so its instructions, and its
prompt cache, stay as they were. A worker on another model than the session's gets the choice for
its own model.

### Replace one

A skill of the same name in any skill folder replaces the built-in one, and `/skills` shows its
folder.

### Leave them out

| Leave out | Every new session | One session |
|---|---|---|
| All | `ARKO_BUILTIN_SKILLS=0` | `--no-builtin-skills` |
| Some | `ARKO_BUILTIN_SKILLS_OFF=prose` | `--no-builtin-skill prose` |

The settings go in the environment or in a `.env` file. Separate several names with commas, and
quote the list in a `.env` file if it has spaces. A flag beats the setting.

`/builtin-skills on` or `off` changes all of them as you go, and `/builtin-skills prose off` one.
Both are rows in `/settings` and on the web page. Before the conversation starts the change reaches
the agents. After that the conversation going on keeps its skills, and new workers and new
conversations get the change.

The session keeps its choice. Resuming with a flag changes it for the conversations that start
after, and a conversation already started keeps the skills it began with. A name that isn't a
built-in skill in the environment setting or in `Options` is skipped, and Arko says so. The
`--no-builtin-skill` flag refuses a name it doesn't know.

## For apps

`Options::builtin_skills` and `Options::builtin_skills_off` do what the flags do, and
`arko::builtin_skills::names()` gives the names they take. The facts from `Details::skills()` mark
each built-in skill (`builtin`), give the path of a skill that replaces one (`replaces_builtin`),
give the folder or file of each skill that isn't built in (`path`) and list the built-in skills left
out (`builtin_off`). `arko::extensions::list` includes the built-in skills as the environment's
settings leave them, and `arko::extensions::list_with` as the app's `builtin_skills` and
`builtin_skills_off` leave them. Each has `builtin` set and an empty `path`. The live settings
(`remote::LiveSettings`) hold the choice in `builtin_skills` and `builtin_skill_list`.

Each `SkillFacts` also has `models`, `workers` and `added`, the record of an agent's save
(`arko::agent_added::SkillRecord`, with the day, the session, the reason and the source) or `None`
for a skill no agent saved. [Listing extensions](extensions.md) has the same on `SkillEntry`, and
`remove_added` removes a skill an agent saved without a session.
