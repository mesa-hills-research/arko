# Skills

A skill is a folder containing `SKILL.md`. The file starts with a name and description in YAML
front matter, followed by instructions. Agents see the name and description and use `load_skill`
when a task calls for the skill. With `auto_load: true` in the front matter, the full skill is
always in their instructions instead.

Arko reads skills in this order:

1. The project's `.agents/skills`, `.claude/skills`, `.skills`, and `.arko/skills`.
2. The `skills` folder in Arko's folder.
3. `~/.agents/skills` and `~/.claude/skills`.

If two skills share a name, the first keeps it and the second loads as `name-2`. `/skills` lists
names, descriptions, and folders. `/skills NAME` shows a skill and its files.

A worker inherits the skills of the agent that started it unless that agent restricts the list.
See [Skills and MCP servers for a
worker](worker-profiles.md#skills-and-mcp-servers-for-a-worker).

## Skills for some models

Two more fields of the front matter decide who sees a skill.

| Field | Effect |
|---|---|
| `models` | The models whose agents list the skill, one name or a list. Other agents can still load it by name. |
| `workers: false` | Only the main agent gets the skill. |

Arko matches each `models` entry against the whole name without regard to case. `*` and `?` work
as in file names. An exact ID like `claude-haiku-5-5` pins the skill to that release. A short
name like `haiku` or a pattern like `gpt-6*` follows a family. `cc:haiku` matches only Haiku in
Claude Code.

For OpenRouter, Arko matches plain names only against its table of known model slugs. For
example, `haiku` matches `openrouter:anthropic/claude-haiku-5.5` but not a lookalike from
another publisher. For other slugs, match the slug directly with a pattern like
`openrouter:openai/gpt-6*`.

`/skills` shows matching models after the folder ("for haiku") and "main agent only" for
`workers: false`. Claude Code ignores both fields in folders shared with Arko.

## Skills the agent saves

The main agent saves a skill with `add_skill`. It can use a folder or Markdown file it wrote
outside the skill folders, a `.zip` or `.skill` bundle, or an HTTPS URL for one. Project skills
go in `.arko/skills`. Git ignores that folder by default (see [the .arko
folder](arko-folder.md)). Skills for every project go in `skills` in Arko's folder.

To update a skill an agent saved, the main agent supplies a complete replacement in the same
scope with `edit_skill`. `add_skill` rejects names already used by an agent's skill.
`edit_skill` rejects names that don't belong to one.

| Save or update | Asks you |
|---|---|
| For every project | Always |
| From a URL | Always |
| With `auto_load: true` | Always |
| For the project, in a [general folder](arko-folder.md#general-folders) | Always |
| For the project | Only with `review-skills` on (see [Approvals](approvals.md#what-asks-first)) |

The request for a skill with `auto_load: true` explains that it loads into every new
conversation. Arko refuses the save if nobody can answer. The usual approval rules apply to an
update that turns `auto_load` off.

`review-skills` covers `add_skill` and `edit_skill`. A skill folder an agent writes with file
tools or the shell still loads like any other project file.

The [approval tray](approvals.md) shows the text, files, source, and who gets the skill. Arko
labels updates and shows the files added, removed, and changed along with the changed lines of
`SKILL.md`.

Arko checks each skill before requesting approval:

- It rejects skills that contain links, exceed 200 files or 1 MB, or have the same name as one
  of your skills. Replacing an agent's skill folder with another folder makes it yours.
- It won't update an agent's skill if you've expanded it beyond 1,000 files and folders or 16
  MB.
- It rejects links for `.arko`, `.arko/skills`, and `skills` so saves stay in the intended
  folder.

When approval is required, Arko writes nothing before you approve. It saves the copy you saw
even if the source changes. If a skill with that name appears or someone edits the skill being
replaced while you decide, Arko cancels the save and the agent asks again. If an edit arrives at
the last moment, Arko keeps the old folder hidden beside the new one and tells the agent where
it is.

The agent can use `load_skill` immediately after a save. The skill appears in the list from the
next conversation on. With `auto_load: true`, it loads automatically in each conversation
starting with the next one instead. New workers get it unless it has `workers: false`.

Arko records each save in `agent-added.json` in its folder. `/skills` marks the skill "added by
the agent" with the date. `/skills NAME` shows why and where it came from. The agent's
`remove_skill` and your `/skills remove NAME` remove only recorded skills, without asking.
Delete your own skills by hand.

## Built-in skills

Arko has three skills built in, so no files are needed.

| Skill | For |
|---|---|
| `prose` | Everything the agents write, from UI text and messages to READMEs, docs, and commit messages |
| `ui-taste` | Seventeen checks for designing, building, or reviewing anything a person sees in a graphical or terminal interface |
| `worker-choice` | Choosing a worker's model, effort, and billing, within what `/worker-billing` allows |

By default `prose` is in the agents' instructions. They load the other two on demand like any
other skill. `/skills` lists all three as built in.

Skills under Active Skills are already loaded. `load_skill` can't load them again. If it can't
find a name, the reply ends with a reminder about active skills in case you requested one.

### Choose how one loads

For each built-in skill, choose automatic or on-demand loading for all models or just some.
Automatic loading adds the full text to the instructions from the start. Every conversation and
worker on those models pays the token cost. Arko stores the settings in `builtin-skills.json` in
its folder:

```json
{
  "prose": {
    "load": "on_demand",
    "models": { "claude-opus-5-5": "auto", "cc:claude-opus-5-5": "on_demand" }
  }
}
```

Set `load` to `auto` or `on_demand`. It applies to models without a match in `models`. Match the
model ID or short name with optional `*` and `?` wildcards. Each pattern applies to one access
method:

| Prefix | Access |
|---|---|
| None | API key |
| `cc:` | Claude Code on the Claude plan |
| `agy:` | Antigravity |
| `openrouter:` | OpenRouter |

For example, `claude-opus-5-5` matches Opus by API key and `cc:claude-opus-5-5` matches Opus on
the plan. Specify both to cover both. The most specific match wins. An exact name takes
precedence over a wildcard pattern and a longer pattern over a shorter one. If equally specific
matches disagree, Arko loads the skill on demand. It preserves simultaneous changes from two
sessions.

| Command | Effect |
|---|---|
| `/builtin-skills` | Shows how each skill loads |
| `/builtin-skills prose auto` or `/builtin-skills prose on-demand` | Sets the choice for every model |
| `/builtin-skills prose auto cc:opus` | Overrides the choice for one model |
| `/builtin-skills prose default cc:opus` | Removes that override |

Arko stores known models by ID (`cc:opus` as `cc:claude-opus-5-5`) and keeps patterns with `*`
as written. Changes apply immediately to new workers and conversations in this session and to
sessions started later.

Each session reads the file at startup and reports anything it skips. Each worker uses the
choice for its own model. Conversations and workers keep their initial choices even when resumed
so their instructions and prompt cache stay intact.

### Replace one

A skill of the same name in any skill folder replaces the built-in one, and `/skills` shows its
folder.

### Leave them out

| Leave out | Every new session | One session |
|---|---|---|
| All | `ARKO_BUILTIN_SKILLS=0` | `--no-builtin-skills` |
| Some | `ARKO_BUILTIN_SKILLS_OFF=prose` | `--no-builtin-skill prose` |

Put the settings in the environment or a `.env` file. Separate names with commas. In `.env`,
quote the list if it contains spaces. Flags override the settings.

Use `/builtin-skills on` or `off` to change all built-in skills during a session. Use
`/builtin-skills prose off` to disable one. Both settings appear in `/settings` and on the web
page. Changes before the conversation starts apply to the agents. Later changes affect only new
workers and conversations.

Arko saves the choice with the session. If you resume with a flag, it applies to new
conversations. Existing conversations keep their initial skills. Arko reports and skips unknown
built-in names in the environment or `Options`. The `--no-builtin-skill` flag rejects unknown
names.

## For apps

`Options::builtin_skills` and `Options::builtin_skills_off` correspond to the command-line
flags. `arko::builtin_skills::names()` returns the accepted names. `Details::skills()` reports
these fields:

- `builtin` marks each built-in skill.
- `replaces_builtin` gives the path of a skill that replaces a built-in one.
- `path` gives the folder or file for each skill that isn't built in.
- `builtin_off` lists omitted built-in skills.

`arko::extensions::list` includes built-in skills according to the environment.
`arko::extensions::list_with` uses the app's `builtin_skills` and `builtin_skills_off` settings.
Each built-in entry has `builtin` set and an empty `path`. `remote::LiveSettings` stores the
choice in `builtin_skills` and `builtin_skill_list`.

Each `SkillFacts` also includes `models`, `workers`, and `added`. The last field holds an
`arko::agent_added::SkillRecord` with the date, session, reason, and source of the save. It's
`None` if no agent saved the skill. [Listing extensions](extensions.md) exposes the same fields
on `SkillEntry`. Use `remove_added` to remove a skill saved by an agent without opening a
session.
