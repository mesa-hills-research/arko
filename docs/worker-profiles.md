# Worker profiles and workers that start workers

The main agent starts workers with `start_agent`. By default they use the session's worker
model. The main agent can specify a model and effort or choose a profile by name. A profile
stores a model, effort, and instructions for workers. A worker can also [start workers of its
own](#workers-that-start-workers).

If a worker stops after a lost login, missing permissions, an OpenAI `cyber_policy`
error, bad settings, a request that is too large, or a reply Arko can't use, its lead gets
the reason. Once the cause is fixed, a message to the worker resumes its conversation.
If the error persists, it stops again. A content refusal ends the run, as does retiring
it or removing its workspace.

## A file for each profile

Each profile is a Markdown file. It starts with `key: value` lines followed by instructions for
every worker that uses it. The file name without `.md` is the profile name.

```markdown
---
description: Judges 3D results against a reference image
model: sol
effort: high
---
You judge 3D models. Compare the render with the reference image on shape, proportions and
materials. Say what is wrong, in order of how much it matters.
```

| Key | Meaning |
|---|---|
| `description` | One line of up to 120 characters, shown in lists. Required |
| `model` | Any name `/model` accepts, including `opus`, `sol`, `cc:haiku`, `agy:neon`, or `openrouter:<slug>`. Defaults to the session's worker model |
| `effort` | `minimal`, `low`, `medium`, `high`, `xhigh`, or `max`, depending on the model |
| `fast` | `true` for fast mode on models that support it |
| `cache` | `long` or `short` for models with a long prompt cache. `1h` and `5m` are aliases for `long` and `short`. On Claude, long is an hour and short is 5 minutes. On OpenAI, long is 12 hours for GPT-5.6 and later with an API key. Short is 30 minutes |
| `nested` | `true` lets a worker start workers up to the session's depth limit. The call takes precedence, so `nested: false` disables this for one worker |
| `skills` | Comma-separated skill names or `none`. Workers get only the listed skills available from the agent that starts them. See [Skills and MCP servers for a worker](#skills-and-mcp-servers-for-a-worker) |
| `mcp` | MCP server names with the same rules as `skills` |
| `made_by` | `agent` when the main agent saved the profile |

Use up to 32 lowercase letters, digits, and hyphens for a name. Start with a letter or digit.
Arko reserves `default`, `main`, `worker`, `lead`, and `all`. Instructions can contain up to
4,000 characters. Arko skips files over 16 KB and accepts Windows line endings and a byte order
mark. `/profiles` shows unreadable files with the reason. They don't hide other profiles.

The main agent chooses whether each worker uses its own git worktree with `isolated` in
`start_agent`. The profile doesn't control this. Arko preserves unknown keys when rewriting a
file, including `isolated` from older versions.

## Where profiles live

| Place | Folder | Who uses it |
|---|---|---|
| This session | `profiles` in the session's folder | This session |
| This project | `.arko/profiles` in the working directory | Every session in the working directory |
| This repository | `.arko/profiles` in the root of the git repository | Every session in the repository |
| Every project | `profiles` in Arko's folder | You, in every project |

If several profiles share a name, Arko uses the first in the order above. Arko reads the files
each time a worker starts, so an edit applies to the next worker without a restart. Existing
workers keep their original setup even if you edit or delete the profile or resume the session.

The main agent saves profiles for the project unless it specifies `session` or `user`. New
sessions in that workspace find the saved profiles. A worker in a separate worktree uses
profiles from the session's working directory because a new worktree contains only committed
files.

Earlier versions stored project and repository profiles in `.agents/profiles`. Other tools read
that folder too. Arko still reads it after `.arko/profiles` in the same location. `/profiles`
shows the folder beside profiles loaded from it.

Arko saves only to `.arko/profiles` and doesn't migrate files automatically. Saving a profile
from `.agents/profiles` writes the new file in `.arko/profiles` and deletes the old one to avoid
duplicate entries. If `.agents/profiles` is accessed through a link, Arko treats it as
read-only, leaves the old copy in place, and tells the agent.

Arko keeps the project's `.arko` folder out of git by default. See [the .arko
folder](arko-folder.md). Arko rejects links for `.arko` and `.arko/profiles` so saves stay
inside the project.

When you work in a subfolder of a git repository, Arko also checks `.arko/profiles` and
`.agents/profiles` at the repository root after the folders in the working directory. To disable
this lookup, turn off "Repo root" under "Worker profiles" in `/settings`. It's on by default.
Arko saves the choice for all projects in `profiles.json` in its folder.

## How a worker's setup is chosen

For model, effort, and prompt cache, settings in `start_agent` take precedence over the profile.
The profile takes precedence over the session's worker model set with `/model worker` or
`--worker-model`.

- If you specify a model without an effort, Arko picks the supported effort closest to the one
  that would otherwise apply.
- Arko rejects an unsupported effort and tells the main agent which levels the model accepts.
- If the session has fast mode on, workers using the session's worker model run in fast mode
  with or without a profile. Workers on other models need `fast: true` in their profiles.
- A worker uses its own handover size (`/handover-at r3 SIZE`), then a size set for its model
  (`/handover-at MODEL SIZE`), then the group's size (`/handover-at workers SIZE`). Otherwise
  it uses its model's default. All sizes are capped at 95% of what the model accepts.
- Profile instructions appear at the start of the worker's first message after the project
  instructions.
- If a model is unavailable, Arko refuses the start and lists the requirements. For example,
  Claude needs `ANTHROPIC_API_KEY` and `cc:` models need a signed-in Claude Code installation.

## What the main agent can do

`worker_options` lists profiles and available models. For each model it shows effort levels,
price, handover size, and prompt cache. For models on a plan it also shows plan usage.

`save_worker_profile` saves a setup under a name. The agent can't replace a profile you made. A
session profile needs no approval. Neither does a project profile if `git check-ignore` confirms
that git ignores its folder. Arko creates an ignored folder by default.

The [approval tray](approvals.md) shows the whole profile and destination folder when Arko needs
your approval:

- The folder is tracked by git or the project is outside a git repository.
- The profile applies to every project.
- The project is a [general folder](arko-folder.md#general-folders) like your home folder. A
  project profile here always requires approval. Choose "Only for this session" to save a
  session profile instead.

If you reject a profile with text in the message box, the agent gets your message and the
transcript reports that nothing was saved. The agent makes the requested changes or responds if
the message concerns something else, then asks again.

Approval covers what Arko writes for the agent. The agent's file tools and shell can write in
the project's `.arko/profiles` just as they can elsewhere in the project. With outside access
enabled they can also write in your Arko folder. Treat project profiles like `AGENTS.md`. Both
the project's authors and the agent can change the text.

## Commands and settings

| Command | What it does |
|---|---|
| `/profiles` | Lists the profiles, those they hide, those that can't be read, and the folders |
| `/profiles NAME` | Shows one profile whole, with its file |
| `/profiles add NAME MODEL [EFFORT] [DESCRIPTION]` | Writes a profile for every project and prints its file to edit |
| `/profiles remove NAME` | Deletes the profile `/profiles` shows under that name |
| `/worker-models agent`, `profiles`, or `session` | Who chooses the workers' models. See below |
| `/worker-billing plans`, `ask`, or `api` | Whether workers may run on models billed per token. See [Worker billing](#worker-billing) |
| `/api-budget DOLLARS`, `on`, or `off` | A daily budget for what is billed per token |
| `/worker-depth 1` to `4` | How many levels of workers the session allows |
| `/worker-retry-cap off`, `on`, or a number | How many failed model requests in a row stop a worker |
| `/message-copies on` or `off` | Whether the agent that started a worker gets a copy of the messages you send the worker |
| `/peer-messages N` | How many messages two linked workers may send each other before their lead writes to either |

`/worker-models` (also `--worker-models`) appears as "Models for workers" in `/settings` and on
the web page. Changes apply to the next worker started.

| Value | Effect |
|---|---|
| `agent` (default) | The main agent chooses a profile, model, and effort for each worker and can save profiles |
| `profiles` | The main agent must use a profile to start a worker |
| `session` | Every worker uses the session's worker model. Only the main agent can start workers |

Sessions saved before this setting existed keep `session` to preserve their original behaviour.

Arko saves the next three settings with the session. They appear under the same names in
`/settings` and on the web page.

- "Worker depth" (`/worker-depth`, `--worker-depth`) sets the number of worker levels and
  defaults to 2. Changes apply to the next worker started. At 1, only the main agent can start
  workers. At higher values the agent starting a worker may let it start workers of its own up
  to the depth limit.
- "Worker retry cap" (`/worker-retry-cap`, `--worker-retry-cap [N]`) is off by default. A worker
  fails after N consecutive failed model requests. `on` and the flag without a number both mean
  10. A model response resets the count. If the worker fails, its workers stop too. The cap
  doesn't apply to the main agent. Changes take effect immediately, including on a running
  worker's next failed request.
- "Message copies" (`/message-copies`, `--message-copies`, `--no-message-copies`) is off by
  default. When on, the agent that started a worker gets a copy of each message you send that
  worker with its next news. The copy doesn't start a turn. When off, that agent doesn't see
  your messages. Changes apply to the next message. Sessions saved before this setting existed
  have it on.

`/peer-messages` sets how many messages two linked workers can send each other. Arko saves the
limit with the session. It defaults to 200. A message from their lead to either worker resets
the count. If a worker reaches the limit, Arko tells it to ask its lead. The framework reads the
limit when it builds the session workflow, so changes apply immediately before the conversation
starts and otherwise when the session reopens.

Workers can be linked by starting them in one group, with `peers` or with `link_agents`. Each
gets a private note when a linked worker finishes, fails, or stops. The note includes the first
lines of the report or the reason for failure or stopping. A working agent reads it at the next
step. `wait_for_agents` returns on the note so a worker waiting for a reviewer can continue. The
note doesn't restart a finished worker. A finished worker reads it when it runs again.

When you resume, Arko tells a worker which of its monitors, moved calls, or commands stopped with
Arko so it can restart the ones it still needs.

A worker replies to you with `message_user`, just as the main agent does when you write to it
while it works. The worker tells the agent that started it only what that agent needs. Replies
appear in the worker's view (`/watch r1` or the worker's view on the web page) and at the line
prompt as "r1 to you".

## Worker billing

`cc:` models run on your Claude plan, `agy:` models on your Google AI plan, and `chatgpt:`
models on your ChatGPT plan. Models on API keys, including `openai:` and `openrouter:`, are
billed per token.

A profile can set `model: chatgpt:sol` or `model: openai:sol` regardless of how the main agent
runs. Plain `sol` uses the [session default](cli.md#models-and-credentials). The main agent
sees both choices in `worker_options`. Approving `openai:sol` for the session covers that name
only. `/cost` shows workers on plans separately from workers billed per token.

Use `/worker-billing` or `--worker-billing` to control whether workers can use models billed per
token. For new sessions you can also set `ARKO_WORKER_BILLING`. The setting appears as "Worker
billing" in `/settings` and on the web page. Changes apply to the next worker started.

| Value | A worker on a model billed per token |
|---|---|
| `plans` | Is refused, and the main agent is told which plan models it can use |
| `ask` (the default) | Starts once you approve it in the [approval tray](approvals.md). The request shows the model and price |
| `api` | Starts without asking |

Approve starts the worker. Turn on "Allow MODEL for this session" in the details before
approving to cover later workers on that model in this session. Reject prevents the worker from
starting. With Include message on, the main agent receives the text in the box with your answer.

Only the main agent can request approval. With `ask`, a worker can't start another worker on a
model billed per token unless you allowed that model for the session. With `plans`, `/model
worker` and profiles the main agent saves accept only plan models. You still choose the main
agent's model. Its instructions tell it to prefer plan models for workers.

`/api-budget` and `--api-budget` set a daily budget in dollars. For new sessions you can also
set `ARKO_API_BUDGET`. The budget is off by default. `on` sets it to $10. Arko counts all
per-token charges across your sessions since local midnight, including the main agent's calls.
Sessions share spending totals through `api-spend.json` in Arko's folder.

When spending reaches the budget, Arko notifies you once. Running workers continue. With `api`,
Arko refuses new workers on models billed per token. With `ask`, Arko requests approval even for
models you already allowed for the session.

`worker_options`, the `/model` picker, and the web page's `/model` choices show a label like
`API, $5/$25` beside models billed per token. The prices are per million input and output tokens
respectively. The result of starting a worker includes this label too.

## Skills and MCP servers for a worker

Workers inherit the skills and MCP servers of the agent that started them. Two exceptions stay
with the main agent. A [skill](skills.md) can set `workers: false` in its front matter and an
[MCP server](mcp.md) can set `"workers": false` in its entry.

To restrict access further, pass `skills` or `mcp` to `start_agent`. Each accepts
comma-separated names, a JSON array of names, or `none`.

```
skills: prose, release-notes
mcp: none
```

- A worker gets exactly the names specified in the call. The agent starting it must have each
  one and be able to share it. Otherwise Arko refuses the start and lists the names that agent
  can share.
- Without either list, the worker inherits its starting agent's access. Workers pass their lists
  on to workers they start. Each level can only narrow access.
- A call overrides `skills` and `mcp` in a profile. If the call omits a field, Arko uses the
  profile's list for that field. Since different agents can use the same profile, Arko grants
  only names the starting agent can share and reports any omissions in the result.
- `save_worker_profile` accepts both fields and refuses names the main agent can't share. The
  approval request lists what workers using that profile get.
- Workers retain their access when a session resumes. Unrestricted workers see skills saved and
  servers added later. Workers with a list see only what's on it.

The start result, `list_agents`, and `/workers` name a set only when it is narrowed. A worker with
no MCP servers isn't offered the `mcp` tool.

## Workers that start workers

When a task splits into smaller tasks, the main agent can let a worker start workers of its own.
Set `nested: true` in `start_agent` or in the profile. The call takes precedence.
`worker_options` marks profiles with this setting.

The worker gets `start_agent`, `list_agents`, `stop_agent`, and `link_agents` in addition to the
usual tools. Its first message starts with a short paragraph about its workers. It lacks
`worker_options` and `save_worker_profile`, so the main agent names the profiles and models in
the task. `list_agents` and the result of each start show what each worker runs.

Each worker reports to the agent that started it. The main agent sees its own workers' reports.
A worker can't report until its workers finish. Arko tells it which are unfinished. Stopping or
ending a worker also stops all workers under it.

| Limit | What it is |
|---|---|
| Worker depth | The session allows 2 levels by default and 4 at most. Workers at the last level can't start workers. Arko ignores `nested` in their profiles and rejects explicit requests for `nested` with an explanation |
| Workers of one worker | At most 8 running or queued at once |
| Models for workers | With `session`, every worker runs the session's worker model and none starts workers. With `profiles`, a worker starts its workers with a profile only |

The agent list, `/workers`, and the web page list workers under the worker that started them.
Stop and failure notices identify the parent in every view ("r2 (under r1) stopped"). The line
prompt and `-p` also show "r2 (under r1) reported". In `/workers` and on the web page, each
worker's card includes the cost of the workers under it. `/cost` counts each worker once.

With message copies on, the worker that started another worker gets a copy of messages you send
to it. Copies arrive as news without starting a turn. Workers use `message_agent` with `lead` to
reach the agent that started them. A worker can let its own workers message each other with
`link_agents` or by starting them with the same `group` in `start_agent`. It can't message
another worker's workers.

`/stop-workers r1` stops r1 and all workers under it. Only the agent that started a worker can
restart it with a message.

If a session closes with a tree of workers running, Arko resumes the tree with each worker's
original setup. If a parent failed and can't run again, Arko stops its worker instead of
relaunching it. The parent can restart that worker with a message. Older versions of Arko can
open the session but list all workers under the main agent.

A Claude Code conversation retains its original tools. Sessions created on Claude Code before
workers could start workers resume without `nested` in `start_agent`. Arko reports this when the
session opens. New sessions include `nested`.

## For apps

`arko::profiles` reads and writes the files without a session, as `arko::extensions` does for
MCP servers and skills. Call it off the UI thread because it reads files.

```rust
use arko::profiles::{self, Author, Place, Profile, Roots};

let roots = Roots::new(arko_folder).workspace(project).session(session_folder);
let listed = profiles::list(&roots);   // active, hidden, and unreadable
let found = profiles::read(&roots, "3d-judge")?;

let mut profile = Profile::new("3d-judge", "Judges 3D results");
profile.model = Some("sol".into());
profiles::save(&roots, Place::User, &profile, Author::User)?;
profiles::delete(&roots, Place::User, "3d-judge")?;
```

`profiles::Preferences` loads and saves profile settings. When the keep-out-of-git setting
changes, `Preferences::save_in` also adds or removes Arko's `.gitignore` in the project's
`.arko` folder. Use `arko::arko_dir::apply_setting` for that step alone.

After saving preferences or the `arko::extension_prefs` switches, call
`Details::refresh_settings` on each open session. This updates its web page without adding
anything to the transcript.

- `Profile::check` checks whether a profile can be saved, including whether Arko knows the model
  and the model accepts the effort.
- `profiles::needs_approval` reports whether the agent needs approval to save.
  `profiles::approval` returns the request for the approval tray.
- `profiles::folders` returns destinations for an "open the folder" button. It lists the
  project's `.arko/profiles` before the older `.agents/profiles`. `Found::reach` names the older
  folder for profiles read there.

To match the terminal and the web page, use `arko::workers` for setting names, commands, and
descriptions. `ModelChoice::label`, `ModelChoice::about`, `WorkerBilling::label`, and
`WorkerBilling::about` provide the text for each value. `arko::models::billing` returns the
picker label for a model billed per token.

`WorkerSummary` describes each worker:

| Field | Meaning |
|---|---|
| `parent` | Worker that started it |
| `depth` | Level in the worker tree (1 for the main agent's workers) |
| `nested` | Whether it can start workers |
| `family_cost_billed`, `family_cost_list` | Cost of this worker and those under it |
| `error` | Full reason for a failure |

The feed sends `Update::WorkerEnded` when a worker finishes, fails, or stops.
`arko::remote::family_order` orders summaries with each worker followed by its workers.
`family_order_with_levels` also returns each worker's level relative to the roots in the list.
